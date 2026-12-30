use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::publish::{HIDDEN_PREFIX, PublishError};
use crate::scan::fs::RECYCLE_BIN_DIRECTORY_NAME;

use super::io::{CHUNK, stream};
use super::*;

fn scratch_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "dn-paths-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[test]
fn canonicalize_existing_ancestors_adopts_case_and_nfc_siblings() {
    let root = scratch_dir("adopt-case-nfc");
    std::fs::create_dir_all(root.join("beabadoobee/loveworm (2019)/disc 1")).unwrap();
    std::fs::create_dir_all(root.join("Beyonc\u{00e9}")).unwrap();
    std::fs::write(
        root.join("beabadoobee/loveworm (2019)/disc 1/01 track.flac"),
        b"audio",
    )
    .unwrap();

    let empty = HashSet::new();
    let mut cache = AncestorDirCache::default();

    // Top-level artist adoption with new album folder.
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            "Beabadoobee/Loveworm (2019)/01.flac",
            &empty,
            &mut cache,
        ),
        "beabadoobee/loveworm (2019)/01.flac"
    );
    // Multi-level nested adoption, never rewriting leaf filename casing.
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            "Beabadoobee/LOVEWORM (2019)/DISC 1/01 TRACK.FLAC",
            &empty,
            &mut cache,
        ),
        "beabadoobee/loveworm (2019)/disc 1/01 TRACK.FLAC"
    );
    // Unicode NFD -> NFC existing directory adoption.
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            "Beyonce\u{0301}/Lemonade/01.flac",
            &empty,
            &mut cache,
        ),
        "Beyonc\u{00e9}/Lemonade/01.flac"
    );
    // New album under adopted artist leaves album component as requested.
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            "Beabadoobee/Beatopia (2022)/01.flac",
            &empty,
            &mut cache,
        ),
        "beabadoobee/Beatopia (2022)/01.flac"
    );

    // New folders (nothing on disk) share one spelling across the cache
    // at any depth, leaving the leaf filename untouched.
    assert_eq!(
        canonicalize_existing_ancestors(&root, "New/Live At X/01.flac", &empty, &mut cache),
        "New/Live At X/01.flac"
    );
    assert_eq!(
        canonicalize_existing_ancestors(&root, "new/Live at X/02.flac", &empty, &mut cache),
        "New/Live At X/02.flac"
    );
    assert_eq!(
        canonicalize_existing_ancestors(&root, "New/Live At X/CD2/01.flac", &empty, &mut cache,),
        "New/Live At X/CD2/01.flac"
    );
    assert_eq!(
        canonicalize_existing_ancestors(&root, "new/Live at X/cd2/02.flac", &empty, &mut cache,),
        "New/Live At X/CD2/02.flac"
    );
    // Existing on-disk folders still win over settled new spellings.
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            "Beabadoobee/New/Live At X/03.flac",
            &empty,
            &mut cache,
        ),
        "beabadoobee/New/Live At X/03.flac"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn canonicalize_existing_ancestors_fails_closed_on_symlinks_files_forbidden_and_twins() {
    let root = scratch_dir("fail-closed");
    let outside = scratch_dir("fail-closed-outside");
    let empty = HashSet::new();

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("linkedartist")).unwrap();
    std::fs::create_dir_all(root.join("outer")).unwrap();
    std::fs::write(root.join("outer/notadir"), b"file").unwrap();
    std::fs::create_dir_all(root.join(RECYCLE_BIN_DIRECTORY_NAME)).unwrap();
    std::fs::create_dir_all(root.join(format!("{HIDDEN_PREFIX}tmp"))).unwrap();
    let lower = root.join("beabadoobee");
    let upper = root.join("BEABADOOBEE");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&upper).unwrap();

    let mut cache = AncestorDirCache::default();

    // Symlinked folded sibling -> fail closed.
    #[cfg(unix)]
    assert_eq!(
        canonicalize_existing_ancestors(&root, "LinkedArtist/Album/01.flac", &empty, &mut cache,),
        "LinkedArtist/Album/01.flac"
    );

    // Regular file at folded sibling -> fail closed, preserving already-adopted outer level.
    assert_eq!(
        canonicalize_existing_ancestors(&root, "Outer/NotADir/01.flac", &empty, &mut cache),
        "outer/NotADir/01.flac"
    );

    // Forbidden directories (`.recycle` and `.droppedneedle-*`) -> fail closed.
    assert_eq!(
        canonicalize_existing_ancestors(&root, ".RECYCLE/Album/01.flac", &empty, &mut cache),
        ".RECYCLE/Album/01.flac"
    );
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            ".DROPPEDNEEDLE-TMP/Album/01.flac",
            &empty,
            &mut cache,
        ),
        ".DROPPEDNEEDLE-TMP/Album/01.flac"
    );

    // Ambiguous twin directories -> fail closed (case-sensitive filesystems).
    if !same_file(&lower, &upper) {
        assert_eq!(
            canonicalize_existing_ancestors(
                &root,
                "Beabadoobee/Loveworm/01.flac",
                &empty,
                &mut cache,
            ),
            "Beabadoobee/Loveworm/01.flac"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn canonicalize_existing_ancestors_preserves_single_album_case_only_rename() {
    let root = scratch_dir("case-only-rename");
    let track = root.join("beabadoobee/Loveworm/01.flac");
    std::fs::create_dir_all(track.parent().unwrap()).unwrap();
    std::fs::write(&track, b"audio").unwrap();

    let freed = HashSet::from([track.clone()]);
    let mut cache = AncestorDirCache::default();
    // When `freed_paths` completely empties `beabadoobee/`, do NOT adopt it
    // so the publisher's two-hop case-only directory rename runs.
    assert_eq!(
        canonicalize_existing_ancestors(&root, "Beabadoobee/Loveworm/01.flac", &freed, &mut cache,),
        "Beabadoobee/Loveworm/01.flac"
    );
    // A second file in the same album adopts the album-scoped rename spelling.
    assert_eq!(
        canonicalize_existing_ancestors(&root, "beabadoobee/Loveworm/02.flac", &freed, &mut cache,),
        "Beabadoobee/Loveworm/02.flac"
    );

    // Once another album stays under `beabadoobee/`, it is no longer emptied,
    // so `Beabadoobee` adopts `beabadoobee`.
    let other = root.join("beabadoobee/Fake It Flowers/01.flac");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, b"other-audio").unwrap();
    // Starting the next album forgets the previous album's rename spelling.
    cache.begin_album();
    assert_eq!(
        canonicalize_existing_ancestors(
            &root,
            "Beabadoobee/Fake It Flowers/02.flac",
            &freed,
            &mut cache,
        ),
        "beabadoobee/Fake It Flowers/02.flac"
    );
    let mut cache2 = AncestorDirCache::default();
    assert_eq!(
        canonicalize_existing_ancestors(&root, "Beabadoobee/Loveworm/01.flac", &freed, &mut cache2,),
        "beabadoobee/Loveworm/01.flac"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A file of three pieces in a folder of its own.
fn file(name: &str) -> (PathBuf, PathBuf) {
    let dir = scratch_dir(name);
    let path = dir.join("000.mp3");
    std::fs::write(&path, vec![7_u8; CHUNK * 3]).expect("file");
    (dir, path)
}

/// Move the times of `path` a second on, as a network filesystem does
/// when it takes the server's.
fn move_times(path: &Path) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open");
    let modified = file
        .metadata()
        .and_then(|meta| meta.modified())
        .expect("mtime");
    file.set_modified(modified + std::time::Duration::from_secs(1))
        .expect("date");
}

/// Times that move during the read, bytes that do not: the read stands,
/// with the identity the file has now.
#[test]
fn a_read_stands_when_only_the_times_moved() {
    let (dir, path) = file("times");
    let (mut open, stat) = open_regular(&path).expect("open");
    let mut first = true;
    let hashed = stream(&path, &mut open, stat, |_| {
        if std::mem::take(&mut first) {
            move_times(&path);
        }
        Ok(())
    })
    .expect("read");
    assert_eq!(hashed, hash_regular_file(&path).expect("hash"));
    assert_ne!(hashed.stat, stat);
    std::fs::remove_dir_all(dir).expect("cleanup");
}

/// Bytes written during the read, size kept: the read is refused.
#[test]
fn a_read_is_refused_when_the_bytes_changed() {
    use std::io::{Seek as _, Write as _};
    let (dir, path) = file("bytes");
    let (mut open, stat) = open_regular(&path).expect("open");
    let mut first = true;
    let read = stream(&path, &mut open, stat, |_| {
        if std::mem::take(&mut first) {
            let mut file = std::fs::File::options()
                .write(true)
                .open(&path)
                .expect("open");
            file.seek(std::io::SeekFrom::Start(0)).expect("seek");
            file.write_all(&[8]).expect("write");
            move_times(&path);
        }
        Ok(())
    });
    assert!(
        matches!(&read, Err(PublishError::Validation(detail)) if detail.to_string().contains("changed while it was read")),
        "{read:?}"
    );
    std::fs::remove_dir_all(dir).expect("cleanup");
}
