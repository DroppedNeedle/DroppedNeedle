use super::*;

#[cfg(unix)]
#[test]
fn only_paths_inside_the_mount_without_a_link_are_kept() {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let lookalike = scratch.join("downloads-other");
    let outside = scratch.join("elsewhere");
    for dir in [&mount.join("job"), &lookalike, &outside] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    std::fs::write(mount.join("job/01.flac"), b"x").expect("file");
    std::fs::write(outside.join("secret.flac"), b"x").expect("file");
    std::fs::write(lookalike.join("01.flac"), b"x").expect("file");
    std::os::unix::fs::symlink(&outside, mount.join("linked-dir")).expect("link");
    std::os::unix::fs::symlink(outside.join("secret.flac"), mount.join("linked.flac"))
        .expect("link");
    std::os::unix::fs::symlink(mount.join("job"), mount.join("inner-link")).expect("link");
    let alias = scratch.join("alias");
    std::os::unix::fs::symlink(&mount, &alias).expect("link");
    let mounts = vec![DownloadsFolder::new(alias.clone())];
    let check = |path: PathBuf| match place(&path, &mounts) {
        Place::Inside(resolved) => Some(resolved),
        Place::Outside => None,
        Place::Unknown => panic!("the mount resolves"),
    };

    let file = mount.join("job/01.flac");
    assert_eq!(check(file.clone()), Some(file.clone()));
    assert_eq!(check(alias.join("job/01.flac")), Some(file.clone()));
    assert_eq!(check(mount.join("job/")), Some(mount.join("job")));
    assert_eq!(check(mount.join("job/../job/./01.flac")), Some(file));
    assert_eq!(
        check(mount.join("job/not-yet.flac")),
        Some(mount.join("job/not-yet.flac"))
    );

    assert_eq!(check(outside.join("secret.flac")), None, "elsewhere");
    assert_eq!(check(mount.join("../elsewhere/secret.flac")), None, "..");
    assert_eq!(check(mount.join("job/../../elsewhere")), None, "..");
    assert_eq!(check(lookalike.join("01.flac")), None, "name prefix");
    assert_eq!(check(mount.join("linked.flac")), None, "top-level link");
    assert_eq!(check(mount.join("linked-dir")), None, "linked folder");
    assert_eq!(
        check(mount.join("linked-dir/secret.flac")),
        None,
        "linked parent"
    );
    assert_eq!(
        check(mount.join("inner-link/01.flac")),
        None,
        "a link is never followed, even to somewhere inside"
    );
    assert_eq!(check(PathBuf::from("job/01.flac")), None, "relative");
    assert_eq!(place(&mount.join("job/01.flac"), &[]), Place::Outside);
    assert_eq!(
        place(&outside.join("secret.flac"), &[scratch.join("gone").into()]),
        Place::Unknown,
        "a folder that does not resolve says nothing about the path"
    );
    assert_eq!(
        place(
            &outside.join("secret.flac"),
            &[scratch.join("gone").into(), alias.into()]
        ),
        Place::Unknown
    );
}

#[cfg(unix)]
#[test]
fn remove_tree_beneath_removes_nested_tree_and_is_idempotent() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-tree").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let category = mount.join("music");
    let job = category.join("droppedneedle-job");
    let sibling = category.join("other-album");
    std::fs::create_dir_all(job.join("disc1/extra")).expect("job tree");
    std::fs::create_dir_all(&sibling).expect("sibling");
    std::fs::write(job.join("cover.jpg"), b"jpg").expect("cover");
    std::fs::write(job.join("album.nfo"), b"nfo").expect("nfo");
    std::fs::write(job.join("disc1/01.flac"), b"flac").expect("track");
    std::fs::write(job.join("disc1/extra/notes.log"), b"log").expect("log");
    std::fs::write(sibling.join("keep.flac"), b"keep").expect("sibling file");

    remove_tree_beneath(std::slice::from_ref(&mount), &job).expect("removes nested tree");
    assert!(!job.exists(), "job folder removed");
    assert!(category.is_dir(), "category folder untouched");
    assert!(sibling.join("keep.flac").is_file(), "sibling untouched");

    remove_tree_beneath(&[mount], &job).expect("missing tree is idempotent");
}

#[cfg(unix)]
#[test]
fn remove_tree_beneath_unlinks_inner_symlinks_without_following() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-inner-link").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let outside = scratch.join("outside");
    let job = mount.join("droppedneedle-job");
    std::fs::create_dir_all(job.join("sub")).expect("job");
    std::fs::create_dir_all(outside.join("dir")).expect("outside");
    std::fs::write(outside.join("secret.txt"), b"secret").expect("secret");
    std::fs::write(outside.join("dir/keep.txt"), b"keep").expect("keep");
    std::fs::write(job.join("sub/file.txt"), b"inner").expect("inner");
    std::os::unix::fs::symlink(outside.join("secret.txt"), job.join("file-link"))
        .expect("file link");
    std::os::unix::fs::symlink(outside.join("dir"), job.join("dir-link")).expect("dir link");
    std::os::unix::fs::symlink(scratch.join("does-not-exist"), job.join("dangling"))
        .expect("dangling link");

    remove_tree_beneath(&[mount], &job).expect("removes job with symlinks");
    assert!(!job.exists(), "job folder removed");
    assert!(
        outside.join("secret.txt").is_file(),
        "outside file untouched"
    );
    assert!(
        outside.join("dir/keep.txt").is_file(),
        "outside directory untouched"
    );
}

#[cfg(unix)]
#[test]
fn remove_tree_beneath_refuses_symlinks_files_root_and_escapes() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-refuse").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let outside = scratch.join("outside");
    std::fs::create_dir_all(mount.join("real")).expect("real");
    std::fs::create_dir_all(outside.join("victim")).expect("victim");
    std::fs::write(mount.join("real/keep.txt"), b"real").expect("real file");
    std::fs::write(mount.join("plain.txt"), b"plain").expect("plain file");
    std::fs::write(outside.join("victim/keep.txt"), b"victim").expect("victim file");
    std::os::unix::fs::symlink(outside.join("victim"), mount.join("linked-job"))
        .expect("linked job");
    std::os::unix::fs::symlink(&outside, mount.join("linked-cat")).expect("linked cat");

    let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount.join("linked-job"))
        .expect_err("symlink target refused");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );
    assert!(outside.join("victim/keep.txt").is_file());
    assert!(mount.join("linked-job").symlink_metadata().is_ok());

    let err = remove_tree_beneath(
        std::slice::from_ref(&mount),
        &mount.join("linked-cat/victim"),
    )
    .expect_err("symlink ancestor refused");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );
    assert!(outside.join("victim/keep.txt").is_file());

    let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount.join("plain.txt"))
        .expect_err("non-directory refused");
    assert_eq!(err.raw_os_error(), Some(libc::ENOTDIR));
    assert!(mount.join("plain.txt").is_file());

    let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount)
        .expect_err("mount root itself refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(mount.join("real/keep.txt").is_file());

    let err = remove_tree_beneath(std::slice::from_ref(&mount), &mount.join("real/../real"))
        .expect_err("parent traversal refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(mount.join("real/keep.txt").is_file());

    let err =
        remove_tree_beneath(&[mount], &outside.join("victim")).expect_err("outside path refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(outside.join("victim/keep.txt").is_file());
}

#[cfg(unix)]
#[test]
fn remove_tree_beneath_missing_intermediate_ok_but_missing_root_fails() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-missing-intermediate")
            .expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");

    // Missing intermediate category subfolder below an existing mount root succeeds.
    remove_tree_beneath(
        std::slice::from_ref(&mount),
        &mount.join("missing-category/droppedneedle-job"),
    )
    .expect("missing intermediate subfolder below mount root is idempotent");

    // Missing mount root itself fails closed with NotFound.
    let missing_mount = scratch.join("missing-mount");
    let err = remove_tree_beneath(
        std::slice::from_ref(&missing_mount),
        &missing_mount.join("music/droppedneedle-job"),
    )
    .expect_err("missing mount root must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[cfg(unix)]
#[test]
fn remove_beneath_if_size_deletes_matching_and_skips_mismatch() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-size").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let album = mount.join("Album");
    std::fs::create_dir_all(&album).expect("album");

    let exact = album.join("01.flac");
    let unknown = album.join("cover.jpg");
    let mismatched = album.join("02.flac");
    std::fs::write(&exact, b"123456").expect("exact");
    std::fs::write(&unknown, b"img").expect("unknown");
    std::fs::write(&mismatched, b"short").expect("mismatched");

    assert!(
        remove_beneath_if_size(std::slice::from_ref(&mount), &exact, Some(6))
            .expect("matching size removes"),
        "matching size returns true"
    );
    assert!(!exact.exists(), "matching file removed");

    assert!(
        remove_beneath_if_size(std::slice::from_ref(&mount), &unknown, None)
            .expect("unknown size removes"),
        "unknown size returns true"
    );
    assert!(!unknown.exists(), "unknown-size file removed");

    assert!(
        !remove_beneath_if_size(&[mount], &mismatched, Some(999))
            .expect("mismatched size returns Ok(false)"),
        "mismatched size returns false"
    );
    assert!(mismatched.is_file(), "mismatched file untouched");
}

#[cfg(unix)]
#[test]
fn remove_beneath_if_size_refuses_symlinks_directories_and_escapes() {
    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine-size-refuse")
        .expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let outside = scratch.join("outside");
    std::fs::create_dir_all(mount.join("subdir")).expect("subdir");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("secret.flac"), b"secret").expect("secret");
    std::fs::write(mount.join("subdir/real.flac"), b"inside").expect("inside");
    std::os::unix::fs::symlink(outside.join("secret.flac"), mount.join("link-out.flac"))
        .expect("out link");
    std::os::unix::fs::symlink(mount.join("subdir/real.flac"), mount.join("link-in.flac"))
        .expect("in link");
    std::os::unix::fs::symlink(&outside, mount.join("linked-dir")).expect("linked dir");

    assert!(
        !remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &mount.join("link-out.flac"),
            Some(6)
        )
        .expect("symlink returns Ok(false)"),
        "symlink to outside is not removed"
    );
    assert!(
        !remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &mount.join("link-out.flac"),
            None
        )
        .expect("symlink with None size returns Ok(false)"),
        "symlink with unknown size is not removed"
    );
    assert!(mount.join("link-out.flac").symlink_metadata().is_ok());
    assert!(outside.join("secret.flac").is_file());

    assert!(
        !remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &mount.join("link-in.flac"),
            Some(6)
        )
        .expect("inside symlink returns Ok(false)"),
        "symlink to inside is not removed"
    );
    assert!(mount.join("subdir/real.flac").is_file());

    assert!(
        !remove_beneath_if_size(std::slice::from_ref(&mount), &mount.join("subdir"), None)
            .expect("directory returns Ok(false)"),
        "directory is not removed"
    );
    assert!(mount.join("subdir").is_dir());

    let err = remove_beneath_if_size(
        std::slice::from_ref(&mount),
        &mount.join("linked-dir/secret.flac"),
        None,
    )
    .expect_err("linked ancestor fails closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );
    assert!(outside.join("secret.flac").is_file());

    let err = remove_beneath_if_size(std::slice::from_ref(&mount), &mount, None)
        .expect_err("mount root itself refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let err = remove_beneath_if_size(
        std::slice::from_ref(&mount),
        &mount.join("subdir/../subdir/real.flac"),
        None,
    )
    .expect_err("parent traversal refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let err = remove_beneath_if_size(&[mount], &outside.join("secret.flac"), None)
        .expect_err("outside path refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

#[cfg(unix)]
#[test]
fn remove_beneath_if_size_missing_vs_missing_root_and_permission_error() {
    use std::os::unix::fs::PermissionsExt as _;

    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    let scratch = droppedneedle_kernel::test_support::ScratchDir::new("confine-size-faults")
        .expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let album = mount.join("Album");
    std::fs::create_dir_all(&album).expect("album");

    // Missing file and missing intermediate folder below an existing root are idempotent.
    assert!(
        !remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &album.join("gone.flac"),
            Some(10)
        )
        .expect("missing file is Ok(false)")
    );
    assert!(
        !remove_beneath_if_size(
            std::slice::from_ref(&mount),
            &mount.join("gone-album/01.flac"),
            Some(10),
        )
        .expect("missing intermediate folder is Ok(false)")
    );

    // Missing mount root fails closed.
    let missing_mount = scratch.join("missing-mount");
    let err = remove_beneath_if_size(
        std::slice::from_ref(&missing_mount),
        &missing_mount.join("Album/01.flac"),
        Some(10),
    )
    .expect_err("missing mount root must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);

    // Linked mount root fails closed.
    let linked_mount = scratch.join("linked-mount");
    std::os::unix::fs::symlink(&mount, &linked_mount).expect("linked mount");
    let err = remove_beneath_if_size(
        std::slice::from_ref(&linked_mount),
        &linked_mount.join("Album/01.flac"),
        Some(10),
    )
    .expect_err("linked mount root must fail closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );

    // Read-only parent directory fails closed with permission error.
    let ro_file = album.join("locked.flac");
    std::fs::write(&ro_file, b"locked").expect("locked file");
    let _guard = RestoreMode(album.clone());
    std::fs::set_permissions(&album, std::fs::Permissions::from_mode(0o555)).expect("chmod 555");
    let err = remove_beneath_if_size(&[mount], &ro_file, Some(6))
        .expect_err("read-only folder must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    drop(_guard);
    assert!(ro_file.is_file(), "locked file stays");
}

#[cfg(unix)]
#[test]
fn exists_beneath_checks_presence_without_following_links() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-exists").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let album = mount.join("Album");
    let outside = scratch.join("outside");
    std::fs::create_dir_all(&album).expect("album");
    std::fs::create_dir_all(&outside).expect("outside");

    let present = album.join("01.flac");
    std::fs::write(&present, b"flac").expect("present");
    std::fs::write(outside.join("secret.flac"), b"secret").expect("secret");
    std::os::unix::fs::symlink(&outside, mount.join("linked-dir")).expect("linked dir");

    assert!(
        exists_beneath(std::slice::from_ref(&mount), &present)
            .expect("present file returns Ok(true)")
    );
    assert!(
        !exists_beneath(std::slice::from_ref(&mount), &album.join("missing.flac"))
            .expect("missing file returns Ok(false)")
    );
    assert!(
        !exists_beneath(
            std::slice::from_ref(&mount),
            &mount.join("missing-album/01.flac"),
        )
        .expect("missing subfolder returns Ok(false)")
    );

    let err = exists_beneath(
        std::slice::from_ref(&mount),
        &mount.join("linked-dir/secret.flac"),
    )
    .expect_err("symlinked ancestor to existing file must fail closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );

    let err = exists_beneath(
        std::slice::from_ref(&mount),
        &mount.join("linked-dir/absent.flac"),
    )
    .expect_err("symlinked ancestor to absent file must fail closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );

    let missing_mount = scratch.join("missing-mount");
    let err = exists_beneath(
        std::slice::from_ref(&missing_mount),
        &missing_mount.join("Album/01.flac"),
    )
    .expect_err("missing mount root must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);

    let linked_mount = scratch.join("linked-mount");
    std::os::unix::fs::symlink(&mount, &linked_mount).expect("linked mount");
    let err = exists_beneath(
        std::slice::from_ref(&linked_mount),
        &linked_mount.join("Album/01.flac"),
    )
    .expect_err("linked mount root must fail closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got: {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn remove_beneath_if_unchanged_missing_vs_missing_root_and_non_regular() {
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-unchanged").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let album = mount.join("Album");
    let outside = scratch.join("outside");
    std::fs::create_dir_all(&album).expect("album");
    std::fs::create_dir_all(&outside).expect("outside");

    let track = album.join("01.flac");
    std::fs::write(&track, b"track-bytes").expect("track");
    let id = identity_beneath(std::slice::from_ref(&mount), &track).expect("identity");

    // Missing file and missing intermediate folder below an existing mount
    // root return Ok(false).
    assert!(
        !remove_beneath_if_unchanged(std::slice::from_ref(&mount), &album.join("gone.flac"), &id,)
            .expect("missing file below existing root is Ok(false)")
    );
    assert!(
        !remove_beneath_if_unchanged(
            std::slice::from_ref(&mount),
            &mount.join("gone-album/01.flac"),
            &id,
        )
        .expect("missing subfolder below existing root is Ok(false)")
    );

    // Missing mount root itself fails closed with NotFound.
    let missing_mount = scratch.join("missing-mount");
    let err = remove_beneath_if_unchanged(
        std::slice::from_ref(&missing_mount),
        &missing_mount.join("Album/01.flac"),
        &id,
    )
    .expect_err("missing mount root must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);

    // Non-regular entry (symlink or directory) is refused even if stamped.
    let link = album.join("link.flac");
    std::os::unix::fs::symlink(outside.join("secret.flac"), &link).expect("link");
    let link_id = Identity::of(&std::fs::symlink_metadata(&link).expect("link meta"));
    assert!(
        !remove_beneath_if_unchanged(std::slice::from_ref(&mount), &link, &link_id)
            .expect("symlink returns Ok(false)"),
        "symlink must not be removed"
    );
    assert!(link.symlink_metadata().is_ok(), "symlink stays");

    let sub = album.join("sub");
    std::fs::create_dir(&sub).expect("sub");
    let sub_id = Identity::of(&std::fs::symlink_metadata(&sub).expect("sub meta"));
    assert!(
        !remove_beneath_if_unchanged(std::slice::from_ref(&mount), &sub, &sub_id)
            .expect("directory returns Ok(false)"),
        "directory must not be removed"
    );
    assert!(sub.is_dir(), "directory stays");

    // Matching regular file is removed.
    assert!(
        remove_beneath_if_unchanged(std::slice::from_ref(&mount), &track, &id)
            .expect("matching file removes")
    );
    assert!(!track.exists(), "matching file removed");
}

#[cfg(unix)]
#[test]
fn remove_dir_if_only_extras_beneath_refuses_symlinks_non_extras_and_root() {
    let extras = ["cover.jpg", "cover.png", "errors.txt"];
    let scratch =
        droppedneedle_kernel::test_support::ScratchDir::new("confine-extras").expect("scratch");
    let scratch = scratch.path().canonicalize().expect("scratch path");
    let mount = scratch.join("downloads");
    let outside = scratch.join("outside");
    std::fs::create_dir_all(&mount).expect("mount");
    std::fs::create_dir_all(outside.join("victim")).expect("victim");
    std::fs::write(outside.join("secret.jpg"), b"secret").expect("secret");
    std::fs::write(outside.join("victim/cover.jpg"), b"victim").expect("victim cover");

    // Extras-only folder is removed.
    let clean = mount.join("Clean Album");
    std::fs::create_dir_all(&clean).expect("clean");
    std::fs::write(clean.join("cover.jpg"), b"jpg").expect("cover");
    std::fs::write(clean.join("errors.txt"), b"err").expect("errors");
    assert!(
        remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &clean, &extras)
            .expect("extras-only removed")
    );
    assert!(!clean.exists(), "extras-only folder removed");

    // Already-missing folder and missing intermediate below existing root return Ok(true).
    assert!(
        remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &clean, &extras)
            .expect("missing folder is Ok(true)")
    );
    assert!(
        remove_dir_if_only_extras_beneath(
            std::slice::from_ref(&mount),
            &mount.join("missing-artist/Album"),
            &extras,
        )
        .expect("missing intermediate is Ok(true)")
    );

    // Non-extra file keeps both itself and cover.jpg intact.
    let mixed = mount.join("Mixed Album");
    std::fs::create_dir_all(&mixed).expect("mixed");
    std::fs::write(mixed.join("cover.jpg"), b"jpg").expect("cover");
    std::fs::write(mixed.join("notes.txt"), b"notes").expect("notes");
    assert!(
        !remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &mixed, &extras)
            .expect("mixed folder returns Ok(false)")
    );
    assert!(mixed.join("cover.jpg").is_file(), "cover.jpg stays");
    assert!(mixed.join("notes.txt").is_file(), "notes.txt stays");

    // Symlinked extra is refused and untouched.
    let linked_extra = mount.join("Linked Extra");
    std::fs::create_dir_all(&linked_extra).expect("linked extra");
    std::os::unix::fs::symlink(outside.join("secret.jpg"), linked_extra.join("cover.jpg"))
        .expect("extra symlink");
    assert!(
        !remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &linked_extra, &extras,)
            .expect("symlinked extra returns Ok(false)")
    );
    assert!(linked_extra.join("cover.jpg").symlink_metadata().is_ok());
    assert!(outside.join("secret.jpg").is_file());

    // Directory named like an extra is refused.
    let dir_extra = mount.join("Dir Extra");
    std::fs::create_dir_all(dir_extra.join("cover.jpg")).expect("dir extra");
    assert!(
        !remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &dir_extra, &extras)
            .expect("directory extra returns Ok(false)")
    );
    assert!(dir_extra.join("cover.jpg").is_dir());

    // Symlinked target folder fails closed.
    let linked_dir = mount.join("Linked Album");
    std::os::unix::fs::symlink(outside.join("victim"), &linked_dir).expect("linked album");
    let err = remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &linked_dir, &extras)
        .expect_err("symlinked dir fails closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got {err:?}"
    );
    assert!(outside.join("victim/cover.jpg").is_file());

    // Symlinked ancestor folder fails closed.
    let linked_parent = mount.join("Linked Artist");
    std::os::unix::fs::symlink(&outside, &linked_parent).expect("linked artist");
    let err = remove_dir_if_only_extras_beneath(
        std::slice::from_ref(&mount),
        &linked_parent.join("victim"),
        &extras,
    )
    .expect_err("symlinked ancestor fails closed");
    assert!(
        beneath::met_a_link(&err),
        "expected link error, got {err:?}"
    );
    assert!(outside.join("victim/cover.jpg").is_file());

    // Mount root itself is refused.
    let err = remove_dir_if_only_extras_beneath(std::slice::from_ref(&mount), &mount, &extras)
        .expect_err("mount root refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Missing mount root fails closed.
    let missing_mount = scratch.join("missing-mount");
    let err = remove_dir_if_only_extras_beneath(
        std::slice::from_ref(&missing_mount),
        &missing_mount.join("Album"),
        &extras,
    )
    .expect_err("missing mount root fails closed");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}
