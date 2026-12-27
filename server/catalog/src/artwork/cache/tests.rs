use std::path::Path;

use super::storage::*;
use super::*;

/// A marker never outlives stored art. A "no art" marker is known in
/// memory until it expires by the cache's clock, and an image stored
/// under its key ends it at once. A failure marker never overwrites a
/// stored image: a background fetch that fails beside a page fetch that
/// stored the cover leaves the cover in place.
#[tokio::test]
async fn markers_never_outlive_stored_art() {
    let root = std::env::temp_dir().join(format!(
        "dn-artwork-markers-{}-{}",
        std::process::id(),
        droppedneedle_kernel::clock::SystemClock.now_ms()
    ));
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_000_000,
    ));
    let cache = ArtworkCache::new(root.clone(), 1024 * 1024, clock.clone());
    let key = "caa:release-group:aff0622e-7bd3-4fb6-9ca3-0fa19dd2340b:500";
    assert!(!cache.loaded_or_start(), "nothing is known before the load");
    cache.ensure_index().await;

    cache.put_miss(key, 60).await;
    assert!(cache.knows_missing(key));
    clock.advance(60_000);
    assert!(!cache.knows_missing(key), "expired with the marker");

    cache.put_miss(key, 60).await;
    cache.put(Some(key), b"cover".to_vec(), "image/jpeg").await;
    assert!(!cache.knows_missing(key), "stored art ends the miss");
    assert!(cache.holds(key));

    let stored = "caa:release-group:aff0622e-7bd3-4fb6-9ca3-0fa19dd2340b:250";
    let hash = cache
        .put(Some(stored), b"cover".to_vec(), "image/jpeg")
        .await;
    cache.put_miss(stored, 900).await;
    assert_eq!(
        cache.key(stored).await,
        Some(KeyEntry::Hit {
            hash,
            content_type: "image/jpeg".to_owned()
        }),
        "a failure never blanks a stored image"
    );
    let _ = std::fs::remove_dir_all(root);
}

fn temp_root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "dn-artwork-{name}-{}-{}",
        std::process::id(),
        droppedneedle_kernel::clock::SystemClock.now_ms()
    ))
}

fn manual_cache(root: &Path, max_bytes: u64) -> ArtworkCache {
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_000_000,
    ));
    ArtworkCache::new(root.to_owned(), max_bytes, clock)
}

fn on_disk(cache: &ArtworkCache, hash: &str) -> bool {
    parse_hex(hash).is_some_and(|digest| blob_path(&cache.root, &digest).is_file())
}

/// The choice of unnamed images is a pure step over the pass's snapshot
/// and the index as it stands: an image goes only when the snapshot had
/// it, no key record names it, nobody used it since and no write is
/// storing or naming it.
#[test]
fn an_orphan_goes_only_while_unnamed_and_unused_since_the_snapshot() {
    let (named, orphan, used_since, written_since, writing) =
        ([1u8; 32], [2u8; 32], [3u8; 32], [4u8; 32], [5u8; 32]);
    let mut index = Index::default();
    for (digest, last_used) in [
        (named, 1),
        (orphan, 2),
        (used_since, 9),
        (written_since, 10),
        (writing, 4),
    ] {
        index.blobs.insert(
            digest,
            BlobUse {
                size: 10,
                last_used,
            },
        );
    }
    index.held.insert(
        KeyId {
            dir: KeyDir::Art,
            name: [9u8; 32],
        },
        named,
    );
    index.writing.insert(writing, 1);
    let snapshot = vec![(named, 1), (orphan, 2), (used_since, 3), (writing, 4)];
    let walked = HashSet::new();
    assert_eq!(
        choose_orphans(&snapshot, &named_images(walked, &index), &index),
        vec![orphan]
    );
}

/// An image a record on disk names is kept even when the index has that
/// record pointing elsewhere: what the walk read counts.
#[test]
fn an_image_only_the_walk_saw_named_is_kept() {
    let (on_disk, in_memory) = ([1u8; 32], [2u8; 32]);
    let mut index = Index::default();
    for digest in [on_disk, in_memory] {
        index.blobs.insert(
            digest,
            BlobUse {
                size: 10,
                last_used: 1,
            },
        );
    }
    index.held.insert(
        KeyId {
            dir: KeyDir::Art,
            name: [9u8; 32],
        },
        in_memory,
    );
    let snapshot = vec![(on_disk, 1), (in_memory, 1)];
    let walked = HashSet::from([on_disk]);
    assert!(choose_orphans(&snapshot, &named_images(walked, &index), &index).is_empty());
}

/// A pass whose walk of the key records met a read error removes no
/// image, even one no record names.
#[tokio::test]
async fn a_walk_with_a_read_error_removes_nothing() {
    let root = temp_root("walk-error");
    let cache = manual_cache(&root, 1024 * 1024);
    let orphan = cache.put(None, b"orphan".to_vec(), "image/jpeg").await;
    let unreadable = root.join(KEYS_DIR).join("ab").join("ab".repeat(32));
    std::fs::create_dir_all(&unreadable).expect("a folder where a record should be");

    cache.full_clean().await;
    assert!(on_disk(&cache, &orphan), "kept after a walk that failed");
    assert_eq!(cache.usage().await.0, 1);

    std::fs::remove_dir_all(&unreadable).expect("folder removed");
    cache.full_clean().await;
    assert!(
        !on_disk(&cache, &orphan),
        "removed once the walk reads cleanly"
    );
    assert_eq!(cache.usage().await, (0, 0));
    let _ = std::fs::remove_dir_all(root);
}

/// A write that names or stores an orphan while the pass runs, after its
/// walk and before its removal step, keeps the image.
#[tokio::test]
async fn a_write_during_the_pass_keeps_its_image() {
    let root = temp_root("pass-race");
    let cache = manual_cache(&root, 1024 * 1024);
    let duplicate = cache.put(None, b"duplicate".to_vec(), "image/jpeg").await;
    let named = cache.put(None, b"named".to_vec(), "image/jpeg").await;
    let unnamed = cache.put(None, b"unnamed".to_vec(), "image/jpeg").await;

    let snapshot = cache.pass_snapshot().expect("index loaded");
    let walk = cache.walk_keys(snapshot).await.expect("walked");
    assert!(walk.clean);
    cache.put(None, b"duplicate".to_vec(), "image/jpeg").await;
    cache
        .put_key("caa:release:named:500", &named, "image/jpeg")
        .await;
    cache.remove_orphans(walk.snapshot, walk.named).await;

    assert!(on_disk(&cache, &duplicate), "a duplicate put keeps it");
    assert!(on_disk(&cache, &named), "a key pointed at it keeps it");
    assert!(!on_disk(&cache, &unnamed), "an untouched orphan goes");
    assert_eq!(
        cache.usage().await,
        (2, (b"duplicate".len() + b"named".len()) as u64)
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A pass whose caller stops waiting during the walk leaves no pass
/// marked running, so the next one runs.
#[tokio::test]
async fn a_pass_dropped_mid_walk_lets_the_next_one_run() {
    let root = temp_root("dropped-pass");
    let cache = manual_cache(&root, 1024 * 1024);
    for n in 0..200u32 {
        let key = format!("caa:release:{n}:500");
        cache
            .put(Some(&key), n.to_le_bytes().to_vec(), "image/jpeg")
            .await;
    }
    let dropped = tokio::time::timeout(Duration::ZERO, cache.full_clean()).await;
    assert!(dropped.is_err(), "dropped while the walk ran");
    assert!(!cache.pass_running.load(Ordering::Acquire));

    let orphan = cache.put(None, b"orphan".to_vec(), "image/jpeg").await;
    cache.full_clean().await;
    assert!(!on_disk(&cache, &orphan), "the next pass ran");
    let _ = std::fs::remove_dir_all(root);
}

/// Filling past the bound evicts down to 90% of it in one pass, least
/// recently read first and never the image just written, and a
/// duplicate put counts its size once.
#[tokio::test]
async fn eviction_frees_a_tenth_least_recently_read_first() {
    let root = temp_root("evict");
    let cache = manual_cache(&root, 1000);
    let image = |n: u8| vec![n; 100];
    let mut hashes = Vec::new();
    for n in 0..10 {
        hashes.push(cache.put(None, image(n), "image/jpeg").await);
    }
    cache.put(None, image(0), "image/jpeg").await;
    assert_eq!(cache.usage().await, (10, 1000), "a duplicate counts once");
    cache.blob(&hashes[1]).await.expect("read");

    let newest = cache.put(None, image(10), "image/jpeg").await;
    assert_eq!(cache.usage().await, (9, 900), "down to 90% in one pass");
    assert!(on_disk(&cache, &newest));
    for (n, hash) in hashes.iter().enumerate() {
        assert_eq!(on_disk(&cache, hash), !matches!(n, 2 | 3), "image {n}");
    }

    cache.put(None, image(11), "image/jpeg").await;
    assert_eq!(
        cache.usage().await,
        (10, 1000),
        "room left for the next write"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The automatic bound: 512 MiB and half a MiB per album, at least
/// 1 GiB, at most a quarter of the volume's room (free plus cached),
/// never under 64 MiB. A set bound is used as it is.
#[test]
fn the_bound_follows_the_library_and_the_volume() {
    const GIB: u64 = 1024 * MIB;
    let plenty = 1024 * GIB;
    assert_eq!(automatic_bound(0, plenty, 0), GIB, "the floor");
    assert_eq!(automatic_bound(2_000, plenty, 0), 1_512 * MIB);
    assert_eq!(automatic_bound(25_000, plenty, 0), 13_012 * MIB);
    assert_eq!(
        automatic_bound(25_000, 20 * GIB, 0),
        5 * GIB,
        "a quarter of the room"
    );
    assert_eq!(
        automatic_bound(25_000, 2 * GIB, 2 * GIB),
        GIB,
        "what it holds counts as room"
    );
    assert_eq!(automatic_bound(2_000, 100 * MIB, 0), 64 * MIB, "the least");

    let root = temp_root("fixed");
    let fixed = manual_cache(&root, 500 * MIB);
    assert_eq!(
        fixed.limit(),
        CacheLimit {
            bytes: 500 * MIB,
            automatic: false
        }
    );
}

/// `forget_keys` removes `:full`, `:1200`, `:500`, `:250`, `:miss`, and
/// `Unreachable` markers from memory and disk without deleting blobs that
/// another key may share, and bumps generations so stale writes are dropped.
#[tokio::test]
async fn forget_keys_evicts_album_keys_preserves_shared_blobs_and_rejects_stale_writes() {
    let root = temp_root("forget-keys");
    let cache = manual_cache(&root, 1024 * 1024);
    let shared_bytes = b"shared-cover-bytes".to_vec();
    let other_key = "caa:release:other-album:500";
    let shared_hash = cache
        .put(Some(other_key), shared_bytes.clone(), "image/jpeg")
        .await;

    let keys: Vec<String> = [
        "caa:release:rel-1:full",
        "caa:release:rel-1:1200",
        "caa:release:rel-1:500",
        "caa:release:rel-1:250",
        "caa:release:rel-1:miss",
        "caa:release-group:rg-1:500",
        "caa:release-group:rg-1:miss",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    cache
        .put(Some(&keys[0]), shared_bytes.clone(), "image/jpeg")
        .await;
    cache
        .put(Some(&keys[1]), b"1200-bytes".to_vec(), "image/jpeg")
        .await;
    cache
        .put(Some(&keys[2]), b"500-bytes".to_vec(), "image/jpeg")
        .await;
    cache.put_unreachable(&keys[3], 60).await;
    cache.put_miss(&keys[4], 600).await;
    cache.put_miss(&keys[5], 600).await;
    cache.put_miss(&keys[6], 600).await;

    let pre_gens: Vec<u64> = keys.iter().map(|k| cache.key_generation(k)).collect();
    assert!(cache.holds(&keys[0]));
    assert!(cache.knows_missing(&keys[4]));
    assert!(cache.knows_missing(&keys[5]));

    cache.forget_keys(&keys).await;

    for (key, pre_gen) in keys.iter().zip(&pre_gens) {
        assert_eq!(cache.key(key).await, None, "{key} removed from disk");
        assert!(!cache.holds(key), "{key} removed from held index");
        assert!(!cache.knows_missing(key), "{key} removed from miss index");
        assert!(
            cache.key_generation(key) > *pre_gen,
            "{key} generation bumped"
        );
    }
    assert!(
        cache.has_blob(&shared_hash).await,
        "shared blob stays on disk"
    );
    assert!(
        cache.holds(other_key),
        "other album key referencing shared blob stays intact"
    );
    assert_eq!(
        cache.key(other_key).await,
        Some(KeyEntry::Hit {
            hash: shared_hash,
            content_type: "image/jpeg".to_owned()
        })
    );

    // Stale writes using pre-forget generations are rejected cleanly.
    assert_eq!(
        cache
            .put_if_generation(&keys[0], pre_gens[0], b"stale-bytes".to_vec(), "image/jpeg")
            .await,
        None
    );
    assert!(
        !cache
            .put_miss_if_generation(&keys[4], pre_gens[4], 600)
            .await
    );
    assert!(
        !cache
            .put_unreachable_if_generation(&keys[3], pre_gens[3], 60)
            .await
    );
    assert_eq!(cache.key(&keys[0]).await, None);
    assert_eq!(cache.key(&keys[4]).await, None);
    assert_eq!(cache.key(&keys[3]).await, None);

    // A write using the post-forget generation succeeds.
    let fresh_gen = cache.key_generation(&keys[0]);
    let fresh_hash = cache
        .put_if_generation(&keys[0], fresh_gen, b"fresh-bytes".to_vec(), "image/jpeg")
        .await
        .expect("post-forget write accepted");
    assert!(cache.holds(&keys[0]));
    assert_eq!(
        cache.key(&keys[0]).await,
        Some(KeyEntry::Hit {
            hash: fresh_hash,
            content_type: "image/jpeg".to_owned()
        })
    );
    let _ = std::fs::remove_dir_all(root);
}

/// `forget_keys` running concurrently with `full_clean` / `walk_keys`
/// neither resurrects forgotten keys into the index nor makes `walk.clean`
/// false (`ErrorKind::NotFound` on unlinked key files is ignored).
#[tokio::test]
async fn forget_keys_during_walk_keys_neither_resurrects_nor_breaks_clean() {
    let root = temp_root("forget-walk-race");
    let cache = manual_cache(&root, 10 * 1024 * 1024);

    let mut targets = Vec::new();
    for n in 0..120u32 {
        let key = format!("caa:release:race-{n}:500");
        cache
            .put(Some(&key), format!("img-{n}").into_bytes(), "image/jpeg")
            .await;
        if n < 60 {
            targets.push(key);
        }
    }
    let orphan = cache.put(None, b"orphan-blob".to_vec(), "image/jpeg").await;
    let miss_key = "caa:release-group:race-miss:500".to_owned();
    cache.put_miss(&miss_key, 600).await;
    targets.push(miss_key.clone());

    let snapshot = cache.pass_snapshot().expect("index loaded");
    cache.pass_running.store(true, Ordering::Release);
    let (walk, ()) = tokio::join!(cache.walk_keys(snapshot), cache.forget_keys(&targets));
    cache.pass_running.store(false, Ordering::Release);
    let walk = walk.expect("walk finished");
    assert!(
        walk.clean,
        "concurrent unlink during walk must not break clean pass"
    );
    for key in &targets {
        assert!(!cache.holds(key), "{key} must not resurrect in held");
        assert!(
            !cache.knows_missing(key),
            "{key} must not resurrect in misses"
        );
        assert_eq!(cache.key(key).await, None, "{key} removed on disk");
    }
    cache.remove_orphans(walk.snapshot, walk.named).await;
    assert!(
        !on_disk(&cache, &orphan),
        "clean walk still reaps orphan blobs"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[tokio::test]
async fn full_clean_uses_in_memory_index_without_reading_known_key_files() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = temp_root("skip-known-reads");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_000_000,
    ));
    let cache = ArtworkCache::new(root.clone(), 1024 * 1024, clock.clone());
    let hit_key = "caa:release-group:known-hit:500";
    let miss_key = "caa:release-group:known-miss:500";
    let hit_hash = cache
        .put(Some(hit_key), b"cover-bytes".to_vec(), "image/jpeg")
        .await;
    cache.put_miss(miss_key, 60).await;
    let orphan = cache
        .put(None, b"orphan-bytes".to_vec(), "image/jpeg")
        .await;

    let hit_path = cache.key_path(hit_key);
    let miss_path = cache.key_path(miss_key);
    // Strip read permissions on both already-indexed key files: if
    // full_clean reads them from disk, it records walk errors and refuses
    // to reap the orphan blob.
    std::fs::set_permissions(&hit_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::set_permissions(&miss_path, std::fs::Permissions::from_mode(0o000)).unwrap();

    cache.full_clean().await;
    assert!(
        !on_disk(&cache, &orphan),
        "full_clean must skip fs::read for known keys so walk stays clean and reaps orphans"
    );
    assert!(on_disk(&cache, &hit_hash), "known hit blob stays");
    assert!(miss_path.exists(), "unexpired known miss stays");

    // Advance past the miss TTL: full_clean must unlink the expired marker
    // using its in-memory expiry without reading the file.
    clock.advance(61_000);
    cache.full_clean().await;
    assert!(
        !miss_path.exists(),
        "expired in-memory miss must be unlinked without reading file"
    );
    assert!(!cache.knows_missing(miss_key));

    let _ = std::fs::set_permissions(&hit_path, std::fs::Permissions::from_mode(0o644));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn write_atomic_unlinks_temp_on_error_and_warns_at_most_once_per_60s() {
    let root = temp_root("atomic-tmp-cleanup");
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("entry.bin");

    let err = write_atomic_with(&target, |temp| {
        std::fs::write(temp, b"partial-data")?;
        Err(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "simulated no space left on device",
        ))
    })
    .expect_err("simulated write failure must propagate");
    assert_eq!(err.kind(), std::io::ErrorKind::StorageFull);
    assert!(!target.exists(), "target must not exist after failed write");
    let leftovers: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        leftovers.is_empty(),
        "partial .tmp file must be unlinked on write error, left: {leftovers:?}"
    );

    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_000_000,
    ));
    let cache = ArtworkCache::new(root.clone(), 1024 * 1024, clock.clone());
    assert!(
        cache.should_warn_write(clock.now_ms()),
        "first failure warns"
    );
    clock.advance(30_000);
    assert!(
        !cache.should_warn_write(clock.now_ms()),
        "repeated failure inside 60s cooldown is suppressed"
    );
    clock.advance(29_999);
    assert!(
        !cache.should_warn_write(clock.now_ms()),
        "still inside 60s cooldown at 59.999s"
    );
    clock.advance(1);
    assert!(
        cache.should_warn_write(clock.now_ms()),
        "warning allowed again once 60s elapsed"
    );
    let _ = std::fs::remove_dir_all(root);
}
