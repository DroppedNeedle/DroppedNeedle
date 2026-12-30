//! Content-addressed cover cache on disk, bounded by size.
//!
//! Layout under `<cache_dir>/covers`:
//!
//! - `blobs/<aa>/<hash>`: image bytes, named by the SHA-256 of the bytes,
//!   so the same picture fetched for a release and its release group, or
//!   found in a folder and served through two routes, is stored once.
//! - `keys/<aa>/<key hash>`: a small text record mapping a lookup key (for
//!   example `caa:release-group:<mbid>:500`) to a blob, or recording that
//!   the archive had no art, or could not be asked, until a given time. A record may also carry the
//!   image's credit (see [`ImageCredit`]). TheAudioDB album
//!   thumbnails keep theirs under `keys-audiodb/` instead, so they can be
//!   forgotten on their own.
//!
//! The bound is either fixed (`COVER_CACHE_MAX_SIZE_MB`) or worked out from
//! the library: 512 MiB plus 0.5 MiB per album, at least 1 GiB, and never
//! more than a quarter of the room on the cache's volume (free space plus
//! what the cache holds), with 64 MiB as the least. An automatic bound is
//! worked out when the index loads and at most hourly after that, while the
//! cache is over it.
//!
//! When the blobs pass the bound, the least recently used ones are deleted
//! until they fill 90% of it, so the next writes have room. A key whose blob
//! was evicted reads as a miss, so the art is fetched again. Eviction also
//! deletes the key records that point at the evicted blobs. A full pass over
//! the key records, dropping orphans and miss markers past their time, runs
//! when the cache loads and at most hourly after that. When that pass read
//! every key record cleanly, it also deletes the images no record names.
//! The index also keeps which key records hold an image and which a fresh
//! "no art" marker, so a library view can tell, without touching the disk,
//! that a cover route would answer 404. Every file operation runs on a
//! blocking thread, and writes go through a temporary file and a rename so
//! a crash never leaves a half-written image behind.

mod storage;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppedneedle_kernel::clock::Clock;

use crate::local::store::LocalCatalog;

pub(crate) use self::storage::blocking;
use self::storage::{
    blob_path, hit_record, key_file, key_id, lock_generations, lock_index, lock_key_io,
    parse_credit, parse_key, write_atomic,
};

/// Least time between two full passes over the key records.
const FULL_CLEAN_EVERY: Duration = Duration::from_secs(3600);
/// Images unlinked per hold of the index lock, so a large removal never
/// keeps other callers waiting long.
const UNLINK_BATCH: usize = 64;
/// Least time between two workings-out of an automatic bound, in ms.
const BOUND_EVERY_MS: i64 = 3_600_000;
/// Key records, by key hash.
const KEYS_DIR: &str = "keys";
/// Key records of TheAudioDB album thumbnails, kept apart so the AudioDB
/// clear can drop them without touching other art.
const AUDIODB_KEYS_DIR: &str = "keys-audiodb";
/// Keys that live in [`AUDIODB_KEYS_DIR`].
pub const AUDIODB_KEY_PREFIX: &str = "audiodb:";
/// Shards serializing key-file mutations for the same key.
const KEY_LOCK_SHARDS: usize = 16;

const MIB: u64 = 1024 * 1024;
/// What an automatic bound starts from before any album is counted.
const AUTO_BASE: u64 = 512 * MIB;
/// What an automatic bound adds per album the library lists.
const AUTO_PER_ALBUM: u64 = MIB / 2;
/// The least an automatic bound asks for while the volume has room.
const AUTO_FLOOR: u64 = 1024 * MIB;
/// The least an automatic bound ever is, however full the volume.
const AUTO_MINIMUM: u64 = 64 * MIB;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// A SHA-256, as bytes.
type Digest = [u8; 32];

/// The images a full pass started from, with their last use, sorted by hash.
type Snapshot = Vec<(Digest, u64)>;

/// Which marker [`ArtworkCache::put_marker`] writes.
#[derive(Debug, Clone, Copy)]
enum Marker {
    Miss,
    Unreachable,
}

/// What a key file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyEntry {
    /// Art stored under this content hash.
    Hit {
        /// SHA-256 of the image bytes.
        hash: String,
        /// MIME type of the bytes.
        content_type: String,
    },
    /// The source had no art; do not ask again before `until` (unix secs).
    Miss {
        /// Unix second the marker expires.
        until: u64,
    },
    /// The source could not be asked (down, refusing, or resting); nothing
    /// is known about the art. Ask again after `until` (unix secs).
    Unreachable {
        /// Unix second the marker expires.
        until: u64,
    },
}

/// Where a credited picture came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CreditSource {
    /// A Wikimedia Commons file.
    WikimediaCommons,
}

/// The credit a picture's source asks for, kept in the picture's key record
/// so the two are stored and dropped together. Text is plain, never HTML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageCredit {
    /// Where the picture came from.
    pub source: CreditSource,
    /// Who made it.
    pub author: Option<String>,
    /// The licence's short name.
    pub licence: Option<String>,
    /// The licence's page, http or https.
    pub licence_url: Option<String>,
    /// The picture's page at its source, http or https.
    pub file_url: String,
}

/// Prefix of the key record line that holds an [`ImageCredit`] as JSON.
const CREDIT_LINE: &str = "credit ";

/// The cache's size bound as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimit {
    /// The bound in bytes.
    pub bytes: u64,
    /// Worked out from the library, rather than set by
    /// `COVER_CACHE_MAX_SIZE_MB`.
    pub automatic: bool,
}

/// The folder a key record lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum KeyDir {
    Art,
    AudioDb,
}

impl KeyDir {
    const ALL: [Self; 2] = [Self::Art, Self::AudioDb];

    fn name(self) -> &'static str {
        match self {
            Self::Art => KEYS_DIR,
            Self::AudioDb => AUDIODB_KEYS_DIR,
        }
    }
}

/// A key record: its folder and the hash of its key, which names its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct KeyId {
    dir: KeyDir,
    name: Digest,
}

/// One blob's bookkeeping for eviction.
#[derive(Debug, Clone, Copy)]
struct BlobUse {
    size: u64,
    last_used: u64,
}

/// In-memory view of the blob directory, built on first use.
#[derive(Debug, Default)]
struct Index {
    blobs: HashMap<Digest, BlobUse>,
    total: u64,
    clock: u64,
    /// When the last full pass over the key records ran.
    last_full_clean: Option<Instant>,
    /// "No art" markers by key record, with the second they expire.
    misses: HashMap<KeyId, u64>,
    /// "Source unreachable" markers by key record, with the second they expire.
    unreachables: HashMap<KeyId, u64>,
    /// Key records that point at an image, with the image they name.
    held: HashMap<KeyId, Digest>,
    /// Images a write is storing or naming right now, by how many writes.
    writing: HashMap<Digest, u32>,
    /// Keys explicitly forgotten while a full pass's walk was running;
    /// `walk_keys` skips merging these so a stale disk read never resurrects
    /// them.
    forgotten_during_clean: HashSet<KeyId>,
}

/// Monotonic per-key generations, used so an older in-flight fetch cannot
/// overwrite a key that was forgotten or cleared since the fetch began.
#[derive(Debug, Default)]
struct KeyGenerations {
    floor: u64,
    per_key: HashMap<KeyId, u64>,
}

impl KeyGenerations {
    fn get(&self, id: &KeyId) -> u64 {
        self.per_key.get(id).copied().unwrap_or(self.floor)
    }

    fn bump(&mut self, id: KeyId) -> u64 {
        let next = self.get(&id).saturating_add(1);
        self.per_key.insert(id, next);
        next
    }

    fn bump_all(&mut self) {
        let max = self
            .per_key
            .values()
            .copied()
            .max()
            .unwrap_or(self.floor)
            .max(self.floor);
        self.floor = max.saturating_add(1);
        self.per_key.clear();
    }
}

impl Index {
    fn touch(&mut self, hash: &Digest) {
        self.clock += 1;
        let clock = self.clock;
        if let Some(entry) = self.blobs.get_mut(hash) {
            entry.last_used = clock;
        }
    }

    /// A write of `hash` starts: the image counts as used, and no full pass
    /// removes it until the write ends.
    fn begin_write(&mut self, hash: &Digest) {
        self.touch(hash);
        *self.writing.entry(*hash).or_default() += 1;
    }

    fn end_write(&mut self, hash: &Digest) {
        if let Some(count) = self.writing.get_mut(hash) {
            *count -= 1;
            if *count == 0 {
                self.writing.remove(hash);
            }
        }
    }
}

/// How the bound is set.
#[derive(Clone)]
enum Limit {
    Fixed(u64),
    Automatic(Arc<AutoBound>),
}

/// An automatic bound: where it reads the library's size and the room on
/// the cache's volume, and what it last worked out.
struct AutoBound {
    albums: LocalCatalog,
    volume: PathBuf,
    bytes: AtomicU64,
    /// When it was last worked out, in ms by the cache's clock.
    worked_out_at: AtomicI64,
    /// Set while one worker works it out.
    working: AtomicBool,
    /// Set once a failed working-out has been logged, until one succeeds.
    failure_logged: AtomicBool,
}

/// The bound worked out from the library's album count, the free space on
/// the cache's volume and what the cache holds now.
fn automatic_bound(albums: u64, free: u64, cached: u64) -> u64 {
    let wanted = AUTO_BASE
        .saturating_add(albums.saturating_mul(AUTO_PER_ALBUM))
        .max(AUTO_FLOOR);
    let room = free.saturating_add(cached) / 4;
    wanted.min(room).max(AUTO_MINIMUM)
}

/// Minimum gap in ms between repeated cover-cache write failure warnings.
const WRITE_WARN_COOLDOWN_MS: i64 = 60_000;

/// The bounded disk cache. Cheap to clone.
#[derive(Clone)]
pub struct ArtworkCache {
    root: PathBuf,
    limit: Limit,
    index: Arc<Mutex<Option<Index>>>,
    clock: Arc<dyn Clock>,
    /// Set once a background index load has been started.
    load_started: Arc<AtomicBool>,
    /// Set while a full pass runs, so two never overlap.
    pass_running: Arc<AtomicBool>,
    /// Set once a key walk's read error has been logged, until a walk reads
    /// cleanly.
    walk_error_logged: Arc<AtomicBool>,
    /// Last write-failure warning timestamp (unix ms), or `i64::MIN` before any.
    last_write_warn_ms: Arc<AtomicI64>,
    /// Monotonic generation per key, preventing stale fetches from writing
    /// over a key after `forget_keys` or `clear`.
    generations: Arc<Mutex<KeyGenerations>>,
    /// Sharded locks serializing key-file mutations for the same key.
    /// Lock order everywhere: `key_io[shard]` -> `generations` -> `index`.
    key_io: Arc<[Mutex<()>; KEY_LOCK_SHARDS]>,
}

impl std::fmt::Debug for ArtworkCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtworkCache")
            .field("root", &self.root)
            .field("limit", &self.limit())
            .finish_non_exhaustive()
    }
}

/// SHA-256 of some bytes.
fn sha256(bytes: &[u8]) -> Digest {
    Sha256::digest(bytes).into()
}

/// Hex SHA-256 of some bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&sha256(bytes))
}

fn to_hex(digest: &Digest) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The digest a 64-character lowercase hex text spells, the form every
/// file name and record here is written in.
fn parse_hex(text: &str) -> Option<Digest> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut digest = [0u8; 32];
    for (byte, pair) in digest.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        let pair = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(digest)
}

impl ArtworkCache {
    /// A cache rooted at `root` (normally `<cache_dir>/covers`), holding at
    /// most `max_bytes` of images, its markers dated by `clock`. Nothing
    /// touches the disk until first use.
    pub fn new(root: PathBuf, max_bytes: u64, clock: Arc<dyn Clock>) -> Self {
        Self::with_limit(root, Limit::Fixed(max_bytes), clock)
    }

    /// A cache rooted at `root` whose bound follows the library: the albums
    /// `albums` lists and the room on the volume holding `volume` (the cache
    /// folder, which exists before `root` does). Nothing touches the disk
    /// until first use.
    pub fn sized_to_library(
        root: PathBuf,
        albums: LocalCatalog,
        volume: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let auto = AutoBound {
            albums,
            volume,
            bytes: AtomicU64::new(AUTO_FLOOR),
            worked_out_at: AtomicI64::new(i64::MIN),
            working: AtomicBool::new(false),
            failure_logged: AtomicBool::new(false),
        };
        Self::with_limit(root, Limit::Automatic(Arc::new(auto)), clock)
    }

    fn with_limit(root: PathBuf, limit: Limit, clock: Arc<dyn Clock>) -> Self {
        Self {
            root,
            limit,
            index: Arc::new(Mutex::new(None)),
            clock,
            load_started: Arc::new(AtomicBool::new(false)),
            pass_running: Arc::new(AtomicBool::new(false)),
            walk_error_logged: Arc::new(AtomicBool::new(false)),
            last_write_warn_ms: Arc::new(AtomicI64::new(i64::MIN)),
            generations: Arc::new(Mutex::new(KeyGenerations::default())),
            key_io: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
        }
    }

    fn warn_write_failed(&self, context: &str, error: &std::io::Error) {
        if self.should_warn_write(self.clock.now_ms()) {
            tracing::warn!(%error, "{context}");
        } else {
            tracing::debug!(%error, "{context}");
        }
    }

    fn should_warn_write(&self, now_ms: i64) -> bool {
        let mut prev = self.last_write_warn_ms.load(Ordering::Relaxed);
        loop {
            if prev != i64::MIN && now_ms.saturating_sub(prev) < WRITE_WARN_COOLDOWN_MS {
                return false;
            }
            match self.last_write_warn_ms.compare_exchange_weak(
                prev,
                now_ms,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => prev = actual,
            }
        }
    }

    /// The bound as it stands and whether it is automatic.
    pub fn limit(&self) -> CacheLimit {
        match &self.limit {
            Limit::Fixed(bytes) => CacheLimit {
                bytes: *bytes,
                automatic: false,
            },
            Limit::Automatic(auto) => CacheLimit {
                bytes: auto.bytes.load(Ordering::Acquire),
                automatic: true,
            },
        }
    }

    /// Whether the index is in memory. When it is not, start loading it in
    /// the background, once, and answer false: a caller that must not wait
    /// on the disk treats the cache as knowing nothing yet.
    pub fn loaded_or_start(&self) -> bool {
        if self.lock().is_some() {
            return true;
        }
        if !self.load_started.swap(true, Ordering::AcqRel) {
            let cache = self.clone();
            tokio::spawn(async move { cache.ensure_index().await });
        }
        false
    }

    /// Whether `key` holds a "no art" marker that has not expired, and no
    /// image. False while the index is not loaded.
    pub fn knows_missing(&self, key: &str) -> bool {
        let id = key_id(key);
        let now = self.unix_now();
        self.lock().as_ref().is_some_and(|index| {
            !index.held.contains_key(&id) && index.misses.get(&id).is_some_and(|until| *until > now)
        })
    }

    /// Whether `key` holds an "unreachable" marker that has not expired, and
    /// no image. False while the index is not loaded.
    pub fn knows_unreachable(&self, key: &str) -> bool {
        let id = key_id(key);
        let now = self.unix_now();
        self.lock().as_ref().is_some_and(|index| {
            !index.held.contains_key(&id)
                && index
                    .unreachables
                    .get(&id)
                    .is_some_and(|until| *until > now)
        })
    }

    /// Whether `key` points at an image, as far as the loaded index knows.
    pub fn holds(&self, key: &str) -> bool {
        let id = key_id(key);
        self.lock()
            .as_ref()
            .is_some_and(|index| index.held.contains_key(&id))
    }

    /// Seconds since the epoch, by the cache's clock.
    pub fn unix_now(&self) -> u64 {
        u64::try_from(self.clock.now_unix()).unwrap_or(0)
    }

    /// Current monotonic generation of `key`. Capture before an outbound fetch
    /// and pass to [`Self::put_if_generation`],
    /// [`Self::put_miss_if_generation`], or
    /// [`Self::put_unreachable_if_generation`] so a stale fetch cannot
    /// overwrite a key forgotten or cleared since the fetch began.
    pub fn key_generation(&self, key: &str) -> u64 {
        let id = key_id(key);
        lock_generations(&self.generations).get(&id)
    }

    /// Drop the named key records from memory and disk without touching any
    /// image blobs (which other keys may still share; the next full clean
    /// reaps unreferenced blobs). Bumps each key's generation so an older
    /// in-flight fetch cannot write back over the forgotten entry.
    pub async fn forget_keys(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        self.ensure_index().await;
        let ids: Vec<KeyId> = keys.iter().map(|key| key_id(key)).collect();
        let root = self.root.clone();
        let index = Arc::clone(&self.index);
        let generations = Arc::clone(&self.generations);
        let key_io = Arc::clone(&self.key_io);
        let pass_running = Arc::clone(&self.pass_running);
        let done = blocking(move || {
            for id in ids {
                let _io = lock_key_io(&key_io, &id);
                lock_generations(&generations).bump(id);
                let path = key_file(&root, &id);
                if let Err(error) = std::fs::remove_file(&path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(%error, path = %path.display(), "cover cache key not forgotten");
                }
                if let Some(index) = lock_index(&index).as_mut() {
                    index.held.remove(&id);
                    index.misses.remove(&id);
                    index.unreachables.remove(&id);
                    if pass_running.load(Ordering::Acquire) {
                        index.forgotten_during_clean.insert(id);
                    }
                }
            }
        })
        .await;
        if done.is_none() {
            tracing::warn!("cover cache forget task failed");
        }
    }

    /// Read a key record.
    pub async fn key(&self, key: &str) -> Option<KeyEntry> {
        self.ensure_index().await;
        let path = self.key_path(key);
        let text = blocking(move || std::fs::read_to_string(path).ok()).await??;
        parse_key(&text)
    }

    /// Whether a blob is on disk, by a metadata check only: no read, and
    /// its place in the eviction order stays as it was.
    pub async fn has_blob(&self, hash: &str) -> bool {
        let Some(digest) = parse_hex(hash) else {
            return false;
        };
        let path = blob_path(&self.root, &digest);
        blocking(move || path.is_file()).await.unwrap_or(false)
    }

    /// Read a blob by content hash, marking it recently used.
    pub async fn blob(&self, hash: &str) -> Option<Vec<u8>> {
        let digest = parse_hex(hash)?;
        let path = blob_path(&self.root, &digest);
        let bytes = blocking(move || std::fs::read(path).ok()).await??;
        if let Some(index) = self.lock().as_mut() {
            index.touch(&digest);
        }
        Some(bytes)
    }

    /// The credit stored with the image under `key`, while that image is on
    /// disk. A record without one, written before credits were kept
    /// included, reads as `None`.
    pub async fn credit(&self, key: &str) -> Option<ImageCredit> {
        let path = self.key_path(key);
        let text = blocking(move || std::fs::read_to_string(path).ok()).await??;
        let Some(KeyEntry::Hit { hash, .. }) = parse_key(&text) else {
            return None;
        };
        if !self.has_blob(&hash).await {
            return None;
        }
        parse_credit(&text)
    }

    /// Store image bytes, optionally under a key, and return their hash.
    /// Evicts old blobs when the cache grows past its bound.
    pub async fn put(&self, key: Option<&str>, bytes: Vec<u8>, content_type: &str) -> String {
        self.put_credited(key, bytes, content_type, None).await
    }

    /// Store image bytes under `key` only if `key`'s generation is still
    /// `expected_generation`. Returns `Some(hash)` when the generation
    /// matched, or `None` when the key was forgotten or cleared since the
    /// generation was read (leaving both the key record and the index
    /// untouched).
    pub async fn put_if_generation(
        &self,
        key: &str,
        expected_generation: u64,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Option<String> {
        self.put_inner(
            Some(key),
            Some(expected_generation),
            bytes,
            content_type,
            None,
        )
        .await
    }

    /// [`ArtworkCache::put`], with `credit` kept in the key record beside
    /// the image.
    pub async fn put_credited(
        &self,
        key: Option<&str>,
        bytes: Vec<u8>,
        content_type: &str,
        credit: Option<&ImageCredit>,
    ) -> String {
        let fallback = sha256_hex(&bytes);
        self.put_inner(key, None, bytes, content_type, credit)
            .await
            .unwrap_or(fallback)
    }

    async fn put_inner(
        &self,
        key: Option<&str>,
        expected_generation: Option<u64>,
        bytes: Vec<u8>,
        content_type: &str,
        credit: Option<&ImageCredit>,
    ) -> Option<String> {
        let id = key.map(key_id);
        if let (Some(id), Some(expected)) = (id, expected_generation)
            && lock_generations(&self.generations).get(&id) != expected
        {
            return None;
        }
        let digest = sha256(&bytes);
        let hash = to_hex(&digest);
        let size = bytes.len() as u64;
        let blob = blob_path(&self.root, &digest);
        let record = id.map(|id| {
            (
                id,
                key_file(&self.root, &id),
                hit_record(&hash, content_type, credit),
            )
        });
        self.ensure_index().await;
        // Noted before the disk is touched, so a full pass that has this
        // image down as an orphan keeps it.
        if let Some(index) = self.lock().as_mut() {
            index.begin_write(&digest);
        }
        let index_arc = Arc::clone(&self.index);
        let generations = Arc::clone(&self.generations);
        let key_io = Arc::clone(&self.key_io);
        let outcome = blocking(move || -> std::io::Result<bool> {
            let mut wrote_blob = false;
            if !blob.exists() {
                write_atomic(&blob, &bytes)?;
                wrote_blob = true;
            }
            if let Some((id, path, text)) = record {
                let _io = lock_key_io(&key_io, &id);
                if let Some(expected) = expected_generation
                    && lock_generations(&generations).get(&id) != expected
                {
                    if let Some(index) = lock_index(&index_arc).as_mut() {
                        index.end_write(&digest);
                        if wrote_blob {
                            index.clock += 1;
                            let used = BlobUse {
                                size,
                                last_used: index.clock,
                            };
                            if index.blobs.insert(digest, used).is_none() {
                                index.total += size;
                            }
                        }
                    }
                    return Ok(false);
                }
                write_atomic(&path, text.as_bytes())?;
                if let Some(index) = lock_index(&index_arc).as_mut() {
                    index.end_write(&digest);
                    index.clock += 1;
                    let used = BlobUse {
                        size,
                        last_used: index.clock,
                    };
                    if index.blobs.insert(digest, used).is_none() {
                        index.total += size;
                    }
                    index.misses.remove(&id);
                    index.unreachables.remove(&id);
                    index.held.insert(id, digest);
                }
            } else if let Some(index) = lock_index(&index_arc).as_mut() {
                index.end_write(&digest);
                index.clock += 1;
                let used = BlobUse {
                    size,
                    last_used: index.clock,
                };
                if index.blobs.insert(digest, used).is_none() {
                    index.total += size;
                }
            }
            Ok(true)
        })
        .await;
        match outcome {
            Some(Ok(true)) => {
                let over = self
                    .lock()
                    .as_ref()
                    .is_some_and(|index| index.total > self.limit().bytes);
                if over {
                    self.make_room(digest).await;
                }
                Some(hash)
            }
            Some(Ok(false)) => None,
            Some(Err(error)) => {
                self.warn_write_failed("cover cache write failed; serving without caching", &error);
                if let Some(index) = self.lock().as_mut() {
                    index.end_write(&digest);
                }
                Some(hash)
            }
            None => {
                if let Some(index) = self.lock().as_mut() {
                    index.end_write(&digest);
                }
                Some(hash)
            }
        }
    }

    /// Point `key` at a blob already stored under `hash`, without reading
    /// or hashing the bytes again.
    pub async fn put_key(&self, key: &str, hash: &str, content_type: &str) {
        let Some(digest) = parse_hex(hash) else {
            return;
        };
        let id = key_id(key);
        self.ensure_index().await;
        // Noted first, like a put, so a running full pass keeps the image.
        let indexed = self.lock().as_mut().map(|index| {
            index.begin_write(&digest);
            index.blobs.contains_key(&digest)
        });
        // An image a pass removed before the write was noted is not named:
        // the record would point at nothing.
        if indexed == Some(false) && !self.has_blob(hash).await {
            if let Some(index) = self.lock().as_mut() {
                index.end_write(&digest);
            }
            tracing::debug!("cover cache key not written: its image is gone");
            return;
        }
        let text = hit_record(hash, content_type, None);
        let target = key_file(&self.root, &id);
        let index_arc = Arc::clone(&self.index);
        let key_io = Arc::clone(&self.key_io);
        let written = blocking(move || -> std::io::Result<()> {
            let _io = lock_key_io(&key_io, &id);
            write_atomic(&target, text.as_bytes())?;
            if let Some(index) = lock_index(&index_arc).as_mut() {
                index.end_write(&digest);
                index.touch(&digest);
                index.misses.remove(&id);
                index.unreachables.remove(&id);
                index.held.insert(id, digest);
            }
            Ok(())
        })
        .await;
        match written {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                self.warn_write_failed("cover cache key not written", &error);
                if let Some(index) = self.lock().as_mut() {
                    index.end_write(&digest);
                }
            }
            None => {
                if let Some(index) = self.lock().as_mut() {
                    index.end_write(&digest);
                }
            }
        }
    }

    /// Record that the source had no art for `key` for `ttl_secs`. A key
    /// that already holds an image still on disk keeps it: a failed fetch
    /// running beside one that succeeded never blanks the stored image.
    pub async fn put_miss(&self, key: &str, ttl_secs: u64) {
        self.put_marker_inner(key, None, Marker::Miss, ttl_secs)
            .await;
    }

    /// Like [`Self::put_miss`], but only writes when `key`'s generation is
    /// still `expected_generation`. Returns `true` when written.
    pub async fn put_miss_if_generation(
        &self,
        key: &str,
        expected_generation: u64,
        ttl_secs: u64,
    ) -> bool {
        self.put_marker_inner(key, Some(expected_generation), Marker::Miss, ttl_secs)
            .await
    }

    /// Record that the source could not be asked about `key`, for
    /// `ttl_secs`. Like [`ArtworkCache::put_miss`], a stored image is kept.
    pub async fn put_unreachable(&self, key: &str, ttl_secs: u64) {
        self.put_marker_inner(key, None, Marker::Unreachable, ttl_secs)
            .await;
    }

    /// Like [`Self::put_unreachable`], but only writes when `key`'s
    /// generation is still `expected_generation`. Returns `true` when written.
    pub async fn put_unreachable_if_generation(
        &self,
        key: &str,
        expected_generation: u64,
        ttl_secs: u64,
    ) -> bool {
        self.put_marker_inner(
            key,
            Some(expected_generation),
            Marker::Unreachable,
            ttl_secs,
        )
        .await
    }

    async fn put_marker_inner(
        &self,
        key: &str,
        expected_generation: Option<u64>,
        marker: Marker,
        ttl_secs: u64,
    ) -> bool {
        let id = key_id(key);
        if let Some(expected) = expected_generation
            && lock_generations(&self.generations).get(&id) != expected
        {
            return false;
        }
        self.ensure_index().await;
        let until = self.unix_now() + ttl_secs;
        let kind = match marker {
            Marker::Miss => "miss",
            Marker::Unreachable => "unreachable",
        };
        let text = format!("{kind}\n{until}\n");
        let root = self.root.clone();
        let index_arc = Arc::clone(&self.index);
        let generations = Arc::clone(&self.generations);
        let key_io = Arc::clone(&self.key_io);
        let (written, write_error) = blocking(move || -> (bool, Option<std::io::Error>) {
            let _io = lock_key_io(&key_io, &id);
            if let Some(expected) = expected_generation
                && lock_generations(&generations).get(&id) != expected
            {
                return (false, None);
            }
            let target = key_file(&root, &id);
            if let Ok(existing) = std::fs::read_to_string(&target)
                && let Some(KeyEntry::Hit { hash, .. }) = parse_key(&existing)
                && parse_hex(&hash).is_some_and(|digest| blob_path(&root, &digest).is_file())
            {
                return (false, None);
            }
            let (ok, write_error) = match write_atomic(&target, text.as_bytes()) {
                Ok(()) => (true, None),
                Err(error) => (false, Some(error)),
            };
            if let Some(index) = lock_index(&index_arc).as_mut() {
                index.held.remove(&id);
                match marker {
                    Marker::Miss if ok => {
                        index.unreachables.remove(&id);
                        index.misses.insert(id, until);
                    }
                    Marker::Unreachable if ok => {
                        index.misses.remove(&id);
                        index.unreachables.insert(id, until);
                    }
                    _ => {
                        index.misses.remove(&id);
                        index.unreachables.remove(&id);
                    }
                }
            }
            (ok, write_error)
        })
        .await
        .unwrap_or((false, None));
        if let Some(error) = write_error {
            self.warn_write_failed("cover cache miss marker not written", &error);
        }
        let due = written
            && self.lock().as_ref().is_some_and(|index| {
                index
                    .last_full_clean
                    .is_none_or(|last| last.elapsed() >= FULL_CLEAN_EVERY)
            });
        if due {
            self.full_clean().await;
        }
        written
    }

    /// Images held and their total size in bytes.
    pub async fn usage(&self) -> (u64, u64) {
        self.ensure_index().await;
        self.lock()
            .as_ref()
            .map_or((0, 0), |index| (index.blobs.len() as u64, index.total))
    }
}
