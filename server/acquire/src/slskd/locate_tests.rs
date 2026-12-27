use super::aliases::pick_identical;
use super::*;

#[cfg(unix)]
#[test]
fn locate_for_removal_matches_exact_leaf_disc_peer_flat_and_unique_sanitized() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("locate-removal").expect("scratch");
    let mount = scratch
        .path()
        .canonicalize()
        .expect("scratch path")
        .join("downloads");
    std::fs::create_dir_all(mount.join("OK Computer")).expect("leaf dir");
    std::fs::create_dir_all(mount.join("Box Set/Disc 1")).expect("disc dir");
    std::fs::create_dir_all(mount.join("alice/nested/Vault")).expect("peer dir");
    std::fs::create_dir_all(mount.join("alice/Direct Album")).expect("peer direct dir");
    std::fs::create_dir_all(mount.join("Album_ Sanitised_")).expect("sanitized dir");
    std::fs::create_dir_all(mount.join("Other Album")).expect("other dir");

    let leaf_file = mount.join("OK Computer/01 Track.flac");
    let nfc_file = mount.join("OK Computer/caf\u{e9}.flac");
    let disc_file = mount.join("Box Set/Disc 1/01 Intro.flac");
    let peer_nested_file = mount.join("alice/nested/Vault/buried.flac");
    let peer_direct_file = mount.join("alice/Direct Album/01.flac");
    let flat_file = mount.join("flat.flac");
    let sanitized_file = mount.join("Album_ Sanitised_/cover.jpg");
    let other_cover = mount.join("Other Album/cover.jpg");

    std::fs::write(&leaf_file, b"leaf12").expect("leaf");
    std::fs::write(&nfc_file, b"nfc123").expect("nfc");
    std::fs::write(&disc_file, b"disc12").expect("disc");
    std::fs::write(&peer_nested_file, b"peer12").expect("peer nested");
    std::fs::write(&peer_direct_file, b"dir123").expect("peer direct");
    std::fs::write(&flat_file, b"flat12").expect("flat");
    std::fs::write(&sanitized_file, b"unique-cover-bytes").expect("sanitized");
    std::fs::write(&other_cover, b"different-size").expect("other cover");

    let locator = Locator::new(mount.clone(), None);

    // Step 1: parent + disc subfolder when parts.len() >= 3.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Box Set\Disc 1\01 Intro.flac", Some(6))
            .expect("locates"),
        Some(disc_file)
    );

    // Step 2: exact leaf folder + NFC alias inside that exact folder.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\OK Computer\01 Track.flac", Some(6))
            .expect("locates"),
        Some(leaf_file.clone())
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\OK Computer\01 Track.flac", None)
            .expect("locates"),
        Some(leaf_file)
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", "@@music\\OK Computer\\cafe\u{301}.flac", Some(6))
            .expect("locates"),
        Some(nfc_file)
    );

    // Step 3: peer-scoped direct folder (works even with unknown size) and bounded nested walk
    // requiring matching leaf folder + known size.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Direct Album\01.flac", None)
            .expect("locates"),
        Some(peer_direct_file)
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Vault\buried.flac", Some(6))
            .expect("locates"),
        Some(peer_nested_file)
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Unknown\buried.flac", Some(6))
            .expect("locates"),
        None,
        "peer walk must not match nested folder whose name does not match leaf"
    );

    // Step 4: flat layout ONLY when parts.len() == 1.
    assert_eq!(
        locator
            .locate_for_removal("alice", "flat.flac", None)
            .expect("locates"),
        Some(flat_file)
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Other\flat.flac", Some(6))
            .expect("locates"),
        None,
        "nested remote filename must never match flat mount file even with known size"
    );

    // Step 5: sanitized top-level folder scan only when size is known, leaf dir missing, and
    // child name matches sanitized/NFC leaf uniquely.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", Some(18))
            .expect("locates"),
        Some(sanitized_file)
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", None)
            .expect("locates"),
        None,
        "sanitized top-level scan requires known byte size"
    );
}

#[cfg(unix)]
#[test]
fn locate_for_removal_fails_closed_on_mismatch_ambiguity_symlinks_and_traversal() {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-removal-fail")
        .expect("scratch");
    let base = scratch.path().canonicalize().expect("scratch path");
    let mount = base.join("downloads");
    let outside = base.join("outside");
    std::fs::create_dir_all(mount.join("Album")).expect("album");
    std::fs::create_dir_all(mount.join("Album_ Sanitised_")).expect("sanitised a");
    std::fs::create_dir_all(mount.join("Album Sanitised")).expect("sanitised b");
    std::fs::create_dir_all(mount.join("bob/Sub1/Dup")).expect("bob sub1");
    std::fs::create_dir_all(mount.join("bob/Sub2/Dup")).expect("bob sub2");
    std::fs::create_dir_all(&outside).expect("outside");

    std::fs::write(mount.join("Album/01.flac"), b"actual").expect("track");
    std::fs::write(mount.join("Album/01. Track One.flac"), b"fuzzy!").expect("fuzzy");
    std::fs::write(mount.join("Album_ Sanitised_/cover.jpg"), b"same-size").expect("cover a");
    std::fs::write(mount.join("Album Sanitised/cover.jpg"), b"same-size").expect("cover b");
    std::fs::write(mount.join("bob/Sub1/Dup/dup.flac"), b"1234").expect("dup1");
    std::fs::write(mount.join("bob/Sub2/Dup/dup.flac"), b"1234").expect("dup2");
    std::fs::write(mount.join("bob/Sub1/Dup/deep.flac"), b"deep").expect("deep");
    std::fs::write(outside.join("secret.flac"), b"secret").expect("secret");

    std::os::unix::fs::symlink(outside.join("secret.flac"), mount.join("Album/linked.flac"))
        .expect("file link");
    std::os::unix::fs::symlink(&outside, mount.join("LinkedDir")).expect("dir link");
    std::os::unix::fs::symlink(&outside, mount.join("linked_peer")).expect("peer link");

    let locator = Locator::new(mount.clone(), None);

    // Size mismatch refused.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album\01.flac", Some(999))
            .expect("locates"),
        None
    );

    // Ambiguous cover.jpg across two sanitized folders matching the same leaf refused.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", Some(9))
            .expect("locates"),
        None
    );

    // Ambiguous duplicate inside peer-scoped folder refused.
    assert_eq!(
        locator
            .locate_for_removal("bob", r"@@music\Dup\dup.flac", Some(4))
            .expect("locates"),
        None
    );

    // No fuzzy fallback for removal.
    assert_eq!(
        locator
            .locate_for_removal(
                "alice",
                r"@@music\Album\Artist - Album - 01 - Track One.flac",
                Some(6),
            )
            .expect("locates"),
        None
    );

    // Symlinks (file, folder, peer dir) refused.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album\linked.flac", Some(6))
            .expect("locates"),
        None
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\LinkedDir\secret.flac", Some(6))
            .expect("locates"),
        None
    );
    assert_eq!(
        locator
            .locate_for_removal("linked_peer", r"@@music\Missing\secret.flac", Some(6))
            .expect("locates"),
        None
    );

    // Traversal, empty name, NUL byte, and dot/slash usernames refused.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"..\..\outside\secret.flac", Some(6))
            .expect("locates"),
        None
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", "", Some(6))
            .expect("locates"),
        None
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", "@@music\\Album\\01\0.flac", Some(6))
            .expect("locates"),
        None
    );
    assert_eq!(
        locator
            .locate_for_removal(".", r"@@music\Dup\deep.flac", Some(4))
            .expect("locates"),
        None,
        "dot username must never find deeply nested files via peer walk"
    );
    assert_eq!(
        locator
            .locate_for_removal("..", r"@@music\Missing\secret.flac", Some(6))
            .expect("locates"),
        None
    );
}

#[cfg(unix)]
#[test]
fn locate_for_removal_prevents_cross_folder_flat_and_peer_false_matches() {
    use std::os::unix::fs::PermissionsExt as _;

    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-removal-strict")
        .expect("scratch");
    let mount = scratch
        .path()
        .canonicalize()
        .expect("scratch path")
        .join("downloads");
    std::fs::create_dir_all(mount.join("Album")).expect("album");
    std::fs::create_dir_all(mount.join("Other Album")).expect("other album");
    std::fs::create_dir_all(mount.join("Album_ Sanitised_")).expect("sanitised");
    std::fs::create_dir_all(mount.join("bob/Album B")).expect("bob other");
    std::fs::create_dir_all(mount.join("Box Set/Disc 1")).expect("box disc");
    std::fs::create_dir_all(mount.join("Disc 1")).expect("top disc");
    std::fs::create_dir_all(mount.join("Locked")).expect("locked");

    // Already-removed Album/01.flac must never match Other Album/01.flac or flat 01.flac.
    std::fs::write(mount.join("Other Album/01.flac"), b"abcdef").expect("other track");
    std::fs::write(mount.join("01.flac"), b"abcdef").expect("flat track");
    std::fs::write(mount.join("Album_ Sanitised_/cover.jpg"), b"cover-123").expect("sanitised");
    std::fs::write(mount.join("bob/Album B/cover.jpg"), b"same-cover").expect("bob cover");
    let box_track = mount.join("Box Set/Disc 1/01.flac");
    std::fs::write(&box_track, b"disc-1").expect("box track");
    std::fs::write(mount.join("Disc 1/01.flac"), b"disc-1").expect("top disc track");
    std::fs::write(mount.join("Locked/01.flac"), b"locked").expect("locked file");

    let locator = Locator::new(mount.clone(), None);

    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album\01.flac", Some(6))
            .expect("locates"),
        None,
        "missing file in existing Album must not match Other Album or flat 01.flac"
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Missing\01.flac", Some(6))
            .expect("locates"),
        None,
        "missing folder must not match unrelated Other Album or flat 01.flac"
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album: Sanitised?\cover.jpg", Some(9))
            .expect("locates"),
        Some(mount.join("Album_ Sanitised_/cover.jpg")),
        "sanitised folder matching remote leaf still resolves"
    );
    assert_eq!(
        locator
            .locate_for_removal("bob", r"@@music\Album A\cover.jpg", None)
            .expect("locates"),
        None,
        "peer walk with unknown size must not cross to bob/Album B"
    );
    assert_eq!(
        locator
            .locate_for_removal("bob", r"@@music\Album A\cover.jpg", Some(10))
            .expect("locates"),
        None,
        "peer walk with known size must not cross to bob/Album B"
    );
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Box Set\Disc 1\01.flac", Some(6))
            .expect("locates"),
        Some(box_track),
        "Box Set/Disc 1 is preferred over unrelated top-level Disc 1"
    );

    // Unreadable (0o000) album folder fails closed with Err instead of returning Ok(None).
    let locked = mount.join("Locked");
    let _guard = RestoreMode(locked.clone());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
    let err = locator
        .locate_for_removal("alice", r"@@music\Locked\01.flac", Some(6))
        .expect_err("unreadable album folder must surface I/O error");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn locate_file_distinguishes_multidisc_parent_and_leaf_folders() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("locate-multidisc").expect("scratch");
    let mount = scratch
        .path()
        .canonicalize()
        .expect("canon")
        .join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");

    // Unrelated top-level Disc 1/01.flac plus Box Set/Disc 1 & Disc 2.
    let top_disc1 = mount.join("Disc 1/01.flac");
    let box_disc1 = mount.join("Box Set/Disc 1/01.flac");
    let box_disc2 = mount.join("Box Set/Disc 2/01.flac");
    for (path, bytes) in [
        (&top_disc1, b"top-11" as &[u8]),
        (&box_disc1, b"box-11"),
        (&box_disc2, b"box-22"),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    }

    // Deep peer layout with same-size files across Disc 1 and Disc 2.
    let peer_disc1 = mount.join("peer/Nested/Anthology/Disc 1/01.flac");
    let peer_disc2 = mount.join("peer/Nested/Anthology/Disc 2/01.flac");
    for path in [&peer_disc1, &peer_disc2] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, b"same-size").expect("write");
    }

    // NFC alias across Disc 1 and Disc 2 under deep folder.
    let nfc_disc1 = mount.join("peer/Cafe/Disc 1/01 Cafe\u{0301}.flac");
    let nfc_disc2 = mount.join("peer/Cafe/Disc 2/01 Cafe\u{0301}.flac");
    for path in [&nfc_disc1, &nfc_disc2] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, b"nfc-audio").expect("write");
    }

    let locator = Locator::new(mount.clone(), None);
    assert_eq!(
        locator.locate_file("alice", r"@@music\Box Set\Disc 1\01.flac", Some(6)),
        Some(box_disc1),
        "step 0 must prefer Box Set/Disc 1 over unrelated top-level Disc 1"
    );
    assert_eq!(
        locator.locate_file("alice", r"@@music\Box Set\Disc 2\01.flac", Some(6)),
        Some(box_disc2),
        "step 0 must resolve Box Set/Disc 2 directly"
    );
    assert_eq!(
        locator.locate_file("peer", r"@@share\Anthology\Disc 2\01.flac", Some(9)),
        Some(peer_disc2),
        "recursive peer walk must prefer Disc 2 parent suffix over Disc 1"
    );
    assert_eq!(
        locator.locate_file(
            "peer",
            "@@share\\Cafe\\Disc 2\\01 Caf\u{00e9}.flac",
            Some(9)
        ),
        Some(nfc_disc2),
        "NFC walk must disambiguate Disc 2 by parent suffix"
    );
}

/// Scratch downloads mount holding the given files (relative path, bytes).
fn mount_with(
    label: &str,
    files: &[(&str, &[u8])],
) -> (droppedneedle_kernel::test_support::ScratchDir, PathBuf) {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new(label).expect("scratch");
    let mount = scratch
        .path()
        .canonicalize()
        .expect("canon")
        .join("downloads");
    for (relative, bytes) in files {
        let path = mount.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
    }
    (scratch, mount)
}

// slskd files a repeated download as `{name}_{ticks}{ext}`; the plain name
// is gone (imported earlier), so only the numbered copies are left.
const FIRST_COPY: &str = "Album/Artist - Album - 02 - Track_639000000000000001.flac";
const SECOND_COPY: &str = "Album/Artist - Album - 02 - Track_639000000000000002.flac";
const WANTED_TRACK: &str = r"@@music\Album\Artist - Album - 02 - Track.flac";
const WANTED_CAFE: &str = "@@share\\Cafe\\01 Caf\u{00e9}.flac";

#[test]
fn locate_file_takes_the_first_of_byte_identical_copies() {
    // Longer than one comparison chunk.
    let audio = vec![7_u8; 200_000];
    let (_scratch, mount) = mount_with(
        "locate-identical-fuzzy",
        &[(FIRST_COPY, &audio), (SECOND_COPY, &audio)],
    );
    assert_eq!(
        Locator::new(mount.clone(), None).locate_file("alice", WANTED_TRACK, Some(200_000)),
        Some(mount.join(FIRST_COPY)),
    );
}

#[test]
fn locate_file_takes_the_first_identical_copy_in_the_peers_folder() {
    let audio = vec![7_u8; 200_000];
    let (_scratch, mount) = mount_with(
        "locate-identical-peer",
        &[
            (&format!("alice/{FIRST_COPY}"), &audio),
            (&format!("alice/{SECOND_COPY}"), &audio),
        ],
    );
    assert_eq!(
        Locator::new(mount.clone(), None).locate_file("alice", WANTED_TRACK, None),
        Some(mount.join(format!("alice/{FIRST_COPY}"))),
        "size unknown"
    );
}

#[test]
fn locate_file_takes_the_first_identical_unicode_alias() {
    // The same name in two folders, neither matching the remote folder.
    let audio = vec![7_u8; 200_000];
    let (_scratch, mount) = mount_with(
        "locate-identical-nfc",
        &[
            ("A/01 Cafe\u{0301}.flac", &audio),
            ("B/01 Cafe\u{0301}.flac", &audio),
        ],
    );
    assert_eq!(
        Locator::new(mount.clone(), None).locate_file("bob", WANTED_CAFE, Some(200_000)),
        Some(mount.join("A/01 Cafe\u{0301}.flac")),
    );
}

#[test]
fn locate_file_refuses_copies_that_differ_or_cannot_be_compared() {
    let audio = vec![7_u8; 200_000];
    let mut other_tail = audio.clone();
    other_tail[199_999] = 8;
    let shorter = &audio[..199_999];

    // Same size, bytes differ only in the last chunk.
    let (_scratch, mount) = mount_with(
        "locate-differ-bytes",
        &[(FIRST_COPY, &audio), (SECOND_COPY, &other_tail)],
    );
    assert_eq!(
        Locator::new(mount, None).locate_file("alice", WANTED_TRACK, Some(200_000)),
        None,
        "same size, different bytes"
    );

    // Different sizes (no expected size to filter them first).
    let (_scratch, mount) = mount_with(
        "locate-differ-size",
        &[
            (&format!("alice/{FIRST_COPY}"), &audio),
            (&format!("alice/{SECOND_COPY}"), shorter),
        ],
    );
    assert_eq!(
        Locator::new(mount, None).locate_file("alice", WANTED_TRACK, None),
        None,
        "different sizes"
    );

    // Unicode alias phase with different bytes.
    let (_scratch, mount) = mount_with(
        "locate-differ-nfc",
        &[
            ("A/01 Cafe\u{0301}.flac", &audio),
            ("B/01 Cafe\u{0301}.flac", &other_tail),
        ],
    );
    assert_eq!(
        Locator::new(mount, None).locate_file("bob", WANTED_CAFE, Some(200_000)),
        None,
        "alias with different bytes"
    );

    // Nine identical copies are one more than are compared.
    let names: Vec<String> = (1..=9)
        .map(|n| format!("Album/Artist - Album - 02 - Track_63900000000000000{n}.flac"))
        .collect();
    let files: Vec<(&str, &[u8])> = names
        .iter()
        .map(|name| (name.as_str(), audio.as_slice()))
        .collect();
    let (_scratch, mount) = mount_with("locate-too-many", &files);
    assert_eq!(
        Locator::new(mount, None).locate_file("alice", WANTED_TRACK, Some(200_000)),
        None,
        "too many copies"
    );
}

#[cfg(unix)]
#[test]
fn locate_file_refuses_identical_looking_copies_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt as _;

    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
        }
    }

    let audio = vec![7_u8; 200_000];
    let (_scratch, mount) = mount_with(
        "locate-unreadable",
        &[(FIRST_COPY, &audio), (SECOND_COPY, &audio)],
    );
    let locked = mount.join(SECOND_COPY);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let _guard = RestoreMode(locked.clone());
    if std::fs::File::open(&locked).is_ok() {
        // Running as root: the mode does not stop the read.
        return;
    }
    assert_eq!(
        Locator::new(mount, None).locate_file("alice", WANTED_TRACK, Some(200_000)),
        None,
    );
}

#[test]
fn locate_for_removal_still_refuses_identical_copies() {
    let audio = vec![7_u8; 200_000];
    let (_scratch, mount) = mount_with(
        "locate-removal-identical",
        &[
            (FIRST_COPY, &audio),
            (SECOND_COPY, &audio),
            ("Album_ Sanitised_/01.flac", &audio),
            ("Album Sanitised/01.flac", &audio),
        ],
    );
    let locator = Locator::new(mount, None);
    // Numbered copies are not the file that was enqueued.
    assert_eq!(
        locator
            .locate_for_removal("alice", WANTED_TRACK, Some(200_000))
            .expect("locates"),
        None
    );
    // Two sanitised folders match the same remote folder.
    assert_eq!(
        locator
            .locate_for_removal("alice", r"@@music\Album: Sanitised?\01.flac", Some(200_000))
            .expect("locates"),
        None
    );
}

#[cfg(unix)]
#[test]
fn pick_identical_refuses_symlinks_and_non_regular_files() {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-pick-confine")
        .expect("scratch");
    let base = scratch.path().canonicalize().expect("canon");
    let mount = base.join("downloads");
    let outside = base.join("outside");
    std::fs::create_dir_all(&mount).expect("mount");
    std::fs::create_dir_all(&outside).expect("outside");

    let audio = vec![7_u8; 4096];
    let real = mount.join("01_a.flac");
    let secret = outside.join("secret.flac");
    std::fs::write(&real, &audio).expect("real");
    std::fs::write(&secret, &audio).expect("secret");

    let link = mount.join("01_b.flac");
    std::os::unix::fs::symlink(&secret, &link).expect("symlink");

    let matches = HashSet::from([real.clone(), link]);
    assert_eq!(
        pick_identical(&mount, matches),
        AliasOutcome::FailClosed(FailKind::Ambiguous, 2),
        "symlink to an outside file must not be followed"
    );

    // A FIFO alongside an empty regular file must fail closed immediately
    // without blocking on open.
    let empty = mount.join("02_a.flac");
    std::fs::write(&empty, b"").expect("empty");
    let fifo = mount.join("02_b.flac");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    let fifo_matches = HashSet::from([empty, fifo]);
    assert_eq!(
        pick_identical(&mount, fifo_matches),
        AliasOutcome::FailClosed(FailKind::Ambiguous, 2),
        "FIFO must be rejected without blocking"
    );
}

#[cfg(unix)]
#[test]
fn pick_identical_accepts_hardlinks_in_sorted_order() {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-pick-hardlink")
        .expect("scratch");
    let base = scratch.path().canonicalize().expect("canon");
    let mount = base.join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");

    let audio = vec![9_u8; 200_000];
    let first = mount.join("01_a.flac");
    let second = mount.join("01_b.flac");
    std::fs::write(&first, &audio).expect("first");
    std::fs::hard_link(&first, &second).expect("hardlink");

    let matches = HashSet::from([second.clone(), first.clone()]);
    assert_eq!(
        pick_identical(&mount, matches),
        AliasOutcome::Hit(first.clone()),
        "hardlinks beneath mount resolve to the first path in sorted order"
    );

    // A third distinct file with matching bytes still resolves to first.
    let copy = mount.join("01_c.flac");
    std::fs::write(&copy, &audio).expect("copy");
    let matches = HashSet::from([copy, second.clone(), first.clone()]);
    assert_eq!(
        pick_identical(&mount, matches),
        AliasOutcome::Hit(first.clone()),
        "hardlinks plus a byte-identical copy resolve to first"
    );

    // A third distinct file with different bytes stays ambiguous.
    let mut altered = audio;
    altered[199_999] = 10;
    let diff = mount.join("01_d.flac");
    std::fs::write(&diff, &altered).expect("diff");
    let matches = HashSet::from([diff, second, first]);
    assert_eq!(
        pick_identical(&mount, matches),
        AliasOutcome::FailClosed(FailKind::Ambiguous, 3),
        "hardlinks alongside a differing file stay ambiguous"
    );
}

#[test]
fn locate_file_finds_numbered_copy_in_expected_folder_above_walk_budget() {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("locate-above-budget")
        .expect("scratch");
    let mount = scratch
        .path()
        .canonicalize()
        .expect("canon")
        .join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");

    // Exceed MAX_WALK_ENTRIES (10,000) across unrelated folders so any
    // whole-mount walk exhausts its budget.
    for dir_idx in 0..11 {
        let filler = mount.join(format!("Filler_{dir_idx:02}"));
        std::fs::create_dir_all(&filler).expect("filler dir");
        for file_idx in 0..1_000 {
            std::fs::write(filler.join(format!("track_{file_idx:04}.flac")), b"")
                .expect("filler file");
        }
    }

    let leaf_audio = vec![1_u8; 128];
    let leaf_file = mount.join("Album/Artist - Album - 02 - Track_639000000000000001.flac");
    std::fs::create_dir_all(leaf_file.parent().expect("parent")).expect("leaf dir");
    std::fs::write(&leaf_file, &leaf_audio).expect("leaf write");

    let grand_audio = vec![2_u8; 130];
    let grand_file = mount.join("Box Set/Disc 1/01 Intro_639000000000000001.flac");
    std::fs::create_dir_all(grand_file.parent().expect("parent")).expect("grand dir");
    std::fs::write(&grand_file, &grand_audio).expect("grand write");

    let san_audio = vec![3_u8; 132];
    let san_file = mount.join("Album_ Sanitised_/03 Finale_639000000000000001.flac");
    std::fs::create_dir_all(san_file.parent().expect("parent")).expect("san dir");
    std::fs::write(&san_file, &san_audio).expect("san write");

    let locator = Locator::new(mount, None);
    assert_eq!(
        locator.locate_file(
            "alice",
            r"@@music\Album\Artist - Album - 02 - Track.flac",
            Some(leaf_audio.len() as i64),
        ),
        Some(leaf_file),
        "numbered copy in {{mount}}/{{leaf}} resolves without hitting whole-mount walk budget"
    );
    assert_eq!(
        locator.locate_file(
            "alice",
            r"@@music\Box Set\Disc 1\01 Intro.flac",
            Some(grand_audio.len() as i64),
        ),
        Some(grand_file),
        "numbered copy in {{mount}}/{{grand}}/{{leaf}} resolves without hitting walk budget"
    );
    assert_eq!(
        locator.locate_file(
            "alice",
            r"@@music\Album: Sanitised?\03 Finale.flac",
            Some(san_audio.len() as i64),
        ),
        Some(san_file),
        "numbered copy in sanitized {{mount}}/{{child}} resolves without hitting walk budget"
    );
}

#[test]
fn locate_file_whole_mount_fuzzy_not_starved_by_nfc_walk() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("locate-no-starve").expect("scratch");
    let mount = scratch
        .path()
        .canonicalize()
        .expect("canon")
        .join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");

    // ~6,000 entries: fits inside one 10,000-entry walk, but two separate
    // walks sharing one 10,000-entry budget starve the second walk.
    for dir_idx in 0..6 {
        let filler = mount.join(format!("Filler_{dir_idx:02}"));
        std::fs::create_dir_all(&filler).expect("filler dir");
        for file_idx in 0..1_000 {
            std::fs::write(filler.join(format!("track_{file_idx:04}.flac")), b"")
                .expect("filler file");
        }
    }

    let audio = vec![5_u8; 140];
    let buried = mount.join("UnexpectedFolder/01 Song_639000000000000001.flac");
    std::fs::create_dir_all(buried.parent().expect("parent")).expect("unexpected dir");
    std::fs::write(&buried, &audio).expect("buried write");

    let locator = Locator::new(mount, None);
    assert_eq!(
        locator.locate_file(
            "alice",
            r"@@music\DifferentAlbum\01 Song.flac",
            Some(audio.len() as i64),
        ),
        Some(buried),
        "whole-mount fuzzy fallback must not be starved by NFC walk"
    );
}
