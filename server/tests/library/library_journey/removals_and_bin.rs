use super::helpers::*;

/// Removing with files moves them into the root's recycle bin, never
/// deletes them; the catalog rows turn missing and a rescan request
/// covers the album's folder.
#[tokio::test]
async fn removal_recycles_files_and_rescan_targets_the_album() {
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-remove").await;
    let first = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    let second = plant(&music, "Band/LP/02.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let album: String =
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db opens")
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("album id");
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");

    let rescan = Mutations::new(&library)
        .rescan_album(&album, "admin")
        .expect("rescan requested");
    assert!(!rescan.run_id.is_empty());
    drain_scans(&library).await;

    let removed = Mutations::new(&library)
        .remove_track_now(&track, seen_track(&library, &track), true, "admin")
        .expect("track removed");
    assert_eq!(removed.track_ids, vec![track.clone()]);
    assert!(!first.exists(), "the file left the album folder");
    let bin = music.join(".recycle");
    assert_eq!(std::fs::read_dir(&bin).expect("bin exists").count(), 1);

    let removed = Mutations::new(&library)
        .remove_album(&album, true, true, "admin")
        .expect("album removed");
    assert_eq!(
        removed.track_ids.len(),
        1,
        "only the indexed track remained"
    );
    assert!(!second.exists());
    assert_eq!(std::fs::read_dir(&bin).expect("bin").count(), 2);
    assert_eq!(
        library
            .scan_store
            .db()
            .query_i64("SELECT COUNT(*) FROM local_tracks WHERE availability = 'missing'")
            .expect("count"),
        2,
        "rows stay, marked missing"
    );
    assert!(
        !Mutations::new(&library)
            .reenable_management(&album, 1, "admin")
            .expect("re-enable answers"),
        "an album that was never excluded reports false"
    );
}

/// What someone else added stays on the server, song by song, until an
/// admin says it goes for everyone. A whole library that merely shows it
/// is nobody's word for it.
#[tokio::test]
async fn what_others_have_is_not_removed_from_the_server() {
    use droppedneedle_library::removal::{Doomed, MutationError, Mutations, OTHERS_HAVE_IT};

    let (_scratch, library, music) = bare_library("lib-others-have").await;
    let songs = ["01", "02"].map(|name| {
        plant(&music, &format!("Band/LP/{name}.flac"), "flac_full_01.flac");
        format!("Band/LP/{name}.flac")
    });
    add_music_root(&library, &music).await;
    let [first, second] = songs.map(|path| {
        library
            .scan_store
            .track_at("music", &path)
            .unwrap()
            .expect("track indexed")
    });
    let db = library.scan_store.db();
    db.run_sql(&format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
           VALUES ('admin', 'A', 'admin', 0), ('bob', 'B', 'user', 0); \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
           SELECT 'bob', local_album_id, 'added', 1 FROM local_tracks WHERE id = '{first}'; \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('bob', '{second}', 'removed', 1);"
    ))
    .expect("seeds");
    let album: String = db
        .read_blocking("test.album", |conn| {
            conn.query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&first],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .expect("album id");
    let mutations = Mutations::new(&library);
    let refused = |what: Doomed<'_>, actor: &str, for_everyone: bool| match mutations.check_others(
        what,
        actor,
        for_everyone,
    ) {
        Ok(()) => false,
        Err(MutationError::Conflict(reason)) if reason == OTHERS_HAVE_IT => true,
        Err(other) => panic!("another refusal: {other:?}"),
    };
    let song = std::slice::from_ref;
    assert!(refused(Doomed::Tracks(song(&first)), "admin", false));
    assert!(refused(Doomed::Album(&album), "admin", false));
    assert!(!refused(Doomed::Tracks(song(&second)), "admin", false));
    assert!(!refused(Doomed::Album(&album), "bob", false));
    assert!(!refused(Doomed::Album(&album), "admin", true));
}

/// Atomic `OTHERS_HAVE_IT` refusal fires inside BOTH non-recycle delete and
/// recycle-bin `publish::remove::commit`, as well as `remove_extras`, whenever
/// another user holds a track via whole-mode `absent` marks, an own-mode
/// partial album, or an open `asked` album/track, and succeeds with
/// `for_everyone: true`.
#[tokio::test]
async fn atomic_others_have_refuses_non_recycle_recycle_and_extras_across_holding_shapes() {
    use droppedneedle_kernel::db::DurableLane;
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::removal::{MutationError, Mutations, OTHERS_HAVE_IT, SeenAlbum};

    let (scratch, library, music) = bare_library("lib-others-atomic").await;
    let bin_dir = scratch.to_path_buf().join("recycle-bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let configured_bin = bin_dir.display().to_string();
    library
        .settings
        .store()
        .update_blocking::<LibraryManagement, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.recycle_bin_path = configured_bin;
                Ok(stored)
            },
        )
        .expect("bin saved");

    for name in ["01", "02", "03"] {
        plant(&music, &format!("Band/LP/{name}.flac"), "flac_full_01.flac");
    }
    add_music_root(&library, &music).await;
    let [t1, t2, t3] = ["01", "02", "03"].map(|name| {
        library
            .scan_store
            .track_at("music", &format!("Band/LP/{name}.flac"))
            .unwrap()
            .expect("track indexed")
    });
    let db = library.scan_store.db();
    let (album, album_rev, listing_rev): (String, i64, i64) = db
        .read_blocking("test.album_revs", |conn| {
            conn.query_row(
                "SELECT a.id, a.row_revision, a.listing_revision \
                 FROM local_albums a JOIN local_tracks t ON t.local_album_id = a.id \
                 WHERE t.id = ?1",
                [&t1],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .expect("album revs");
    db.run_sql(
        "INSERT INTO auth_users (id, display_name, role, created_at, library_mode, adds_need_approval) VALUES \
           ('admin', 'A', 'admin', 0, 'whole', 0), \
           ('whole_u', 'W', 'user', 0, 'whole', 0), \
           ('own_part', 'P', 'user', 0, 'own', 0), \
           ('own_ask', 'K', 'user', 0, 'own', 1);",
    )
    .expect("users");

    let mutations = Mutations::new(&library);

    // 1. Non-recycle path (`delete_files = false`): whole-mode user with `added` album + `absent`
    //    mark on t1 still sees t1, refusing both remove_track_now_for and remove_album_now_for.
    db.run_sql(&format!(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
           VALUES ('whole_u', '{album}', 'added', 10); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('whole_u', '{t1}', 'absent', 10);"
    ))
    .expect("seed whole absent");
    let err = mutations
        .remove_track_now_for(&t1, seen_track(&library, &t1), false, "admin", false)
        .expect_err("non-recycle remove_track must refuse for whole-mode absent mark");
    assert!(
        matches!(err, MutationError::Conflict(r) if r == OTHERS_HAVE_IT),
        "{err:?}"
    );
    let err = mutations
        .remove_album_now_for(
            &album,
            SeenAlbum {
                revision: album_rev,
                listing_revision: listing_rev,
            },
            false,
            true,
            "admin",
            false,
        )
        .expect_err("non-recycle remove_album must refuse");
    assert!(
        matches!(err, MutationError::Conflict(r) if r == OTHERS_HAVE_IT),
        "{err:?}"
    );
    db.run_sql("DELETE FROM library_user_track_marks; DELETE FROM library_user_albums;")
        .expect("clear");

    // 2. Recycle-bin `publish::remove::commit` path (`delete_files = true`):
    //    own-mode partial album (owns t2, t1/t3 absent) refuses t2 until `for_everyone = true`.
    db.run_sql(&format!(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
           VALUES ('own_part', '{album}', 'added', 10); \
         INSERT INTO library_user_partial_albums (user_id, local_album_id, whole_asked) \
           VALUES ('own_part', '{album}', 0); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('own_part', '{t1}', 'absent', 10), ('own_part', '{t3}', 'absent', 10);"
    ))
    .expect("seed own partial");
    let err = mutations
        .remove_track_now_for(&t2, seen_track(&library, &t2), true, "admin", false)
        .expect_err("recycle remove_track must refuse for own-mode partial holder");
    assert!(
        matches!(err, MutationError::Conflict(r) if r == OTHERS_HAVE_IT),
        "{err:?}"
    );
    mutations
        .remove_track_now_for(&t2, seen_track(&library, &t2), true, "admin", true)
        .expect("recycle remove_track with for_everyone = true must succeed");
    assert!(
        !music.join("Band/LP/02.flac").exists(),
        "02.flac must be moved to recycle bin"
    );
    db.run_sql(
        "DELETE FROM library_user_track_marks; DELETE FROM library_user_partial_albums; \
         DELETE FROM library_user_albums;",
    )
    .expect("clear");

    // 3. Open `asked` album refuses recycle removal of t3 until `for_everyone = true`.
    db.run_sql(&format!(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
           VALUES ('own_ask', '{album}', 'asked', 10);"
    ))
    .expect("seed own ask");
    let err = mutations
        .remove_track_now_for(&t3, seen_track(&library, &t3), true, "admin", false)
        .expect_err("recycle remove_track must refuse for open album ask");
    assert!(
        matches!(err, MutationError::Conflict(r) if r == OTHERS_HAVE_IT),
        "{err:?}"
    );
    mutations
        .remove_track_now_for(&t3, seen_track(&library, &t3), true, "admin", true)
        .expect("recycle remove_track with for_everyone = true must succeed");
    assert!(
        !music.join("Band/LP/03.flac").exists(),
        "03.flac must be moved to recycle bin when for_everyone = true"
    );

    // 4. `remove_extras` (via edition/extras endpoint) refuses without `for_everyone` when another
    //    user holds the extra track in a partial album, and succeeds with `for_everyone: true`.
    let rig = Rig::start("lib-others-extras").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let rig_music = app.config.root_app_dir.join("music");
    let (ed_album, fit) = identified_album(&rig, &rig_music, "album-extra-guard").await;
    // Plant a 3rd file on the identified 2-track edition so it is an edition extra.
    let extra_path = plant(
        &rig_music,
        "album-extra-guard/03-bonus.flac",
        "flac_full_01.flac",
    );
    let mut commits = rig.scan_store.db().commits();
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{ed_album}/rescan"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while rig
        .scan_store
        .track_at("music", "album-extra-guard/03-bonus.flac")
        .unwrap()
        .is_none()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "03-bonus.flac was not indexed by album rescan"
        );
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), commits.changed()).await;
    }
    rig.identify.set_recall(recall_of(vec![fit]));
    let (status, plan) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{ed_album}/edition/plan"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let id_rev = plan["identity_revision"].as_i64().expect("id rev");
    let extra_entry = plan["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|f| f["fate"] != json!("keep"))
        .expect("extra file");
    let extra_id = extra_entry["local_track_id"]
        .as_str()
        .expect("extra track id")
        .to_owned();
    let extra_disk_path = std::path::PathBuf::from(
        rig.scan_store
            .db()
            .read_blocking("test.extra_path", |conn| {
                conn.query_row(
                    "SELECT file_path FROM local_tracks WHERE id = ?1",
                    [&extra_id],
                    |row| row.get::<_, String>(0),
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .expect("extra file_path"),
    );
    let _ = extra_path;
    let bob = app.login_user("bob").await;
    app.seed(format!(
        "UPDATE auth_users SET library_mode = 'own' WHERE id = '{}'; \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
           VALUES ('{}', '{ed_album}', 'added', 10); \
         INSERT INTO library_user_partial_albums (user_id, local_album_id, whole_asked) \
           VALUES ('{}', '{ed_album}', 0);",
        bob.user_id, bob.user_id, bob.user_id
    ))
    .await;
    let extras_uri = format!("/api/v3/library/albums/{ed_album}/edition/extras/remove");
    let (status, body) = app
        .call(
            "POST",
            &extras_uri,
            &headers,
            Some(json!({
                "track_ids": [&extra_id],
                "expected_identity_revision": id_rev,
                "for_everyone": false
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("OTHERS_HAVE_IT"), "{body}");
    assert!(
        extra_disk_path.exists(),
        "extra file must remain on disk after refusal"
    );

    let (status, body) = app
        .call(
            "POST",
            &extras_uri,
            &headers,
            Some(json!({
                "track_ids": [&extra_id],
                "expected_identity_revision": id_rev,
                "for_everyone": true
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !extra_disk_path.exists(),
        "extra file recycled when for_everyone = true"
    );
}

/// The bin Library Management names is the one removals use. While it
/// can't be reached a removal is refused, saying so, the file stays and no
/// `.recycle` stands in; once it can be, the file lands in that folder.
#[tokio::test]
async fn removals_use_the_bin_library_management_names() {
    use droppedneedle_kernel::db::DurableLane;
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::removal::{MutationError, Mutations, RECYCLE_BIN_UNKNOWN};
    use std::os::unix::fs::PermissionsExt as _;

    let (scratch, library, music) = bare_library("lib-remove-named-bin").await;
    let file = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
    let vault = scratch.to_path_buf().join("vault");
    let bin = vault.join("bin");
    std::fs::create_dir_all(&bin).expect("bin made");
    let configured = bin.display().to_string();
    library
        .settings
        .store()
        .update_blocking::<LibraryManagement, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.recycle_bin_path = configured;
                Ok(stored)
            },
        )
        .expect("bin saved");

    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o000)).expect("locked");
    let refused = std::fs::read_dir(&vault).is_err().then(|| {
        Mutations::new(&library).remove_track_now(
            &track,
            seen_track(&library, &track),
            true,
            "admin",
        )
    });
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o755)).expect("unlocked");
    if let Some(refused) = refused {
        let Err(MutationError::Conflict(reason)) = refused else {
            panic!("expected a refusal");
        };
        assert_eq!(reason.code, RECYCLE_BIN_UNKNOWN);
        assert!(reason.message.contains("nothing was removed"), "{reason:?}");
        assert!(file.exists(), "the file stays");
        assert!(!music.join(".recycle").exists(), "no other bin stood in");
    }

    Mutations::new(&library)
        .remove_track_now(&track, seen_track(&library, &track), true, "admin")
        .expect("track removed");
    assert!(!file.exists());
    assert_eq!(
        std::fs::read_dir(&bin).expect("bin").count(),
        2,
        "the removal's entry and the bin's marker"
    );
    assert!(!music.join(".recycle").exists());
}

/// A removal is refused while the bin's folder lacks the marker its first
/// use left (an empty folder where a share is not mounted), and the file
/// stays; the settings say so and offer the folder. An admin who moved the
/// bin uses it: a stale path is refused, the saved one is marked again and
/// the removal lands there.
#[tokio::test]
async fn a_bin_without_its_marker_waits_until_an_admin_uses_the_folder() {
    use droppedneedle_kernel::db::DurableLane;
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::removal::{MutationError, Mutations, RECYCLE_BIN_UNKNOWN};
    // The name the docs tell people to leave in place.
    const BIN_MARKER: &str = ".droppedneedle-recycle-bin";

    let rig = Rig::start("lib-remove-unmarked-bin").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let first = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    let second = plant(&music, "Band/LP/02.flac", "flac_full_02.flac");
    app.add_library_folder("music", &music).await;
    let vault = app.config.root_app_dir.join("vault");
    let bin = vault.join("bin");
    std::fs::create_dir_all(&bin).expect("bin made");
    let configured = bin.display().to_string();
    let saved = configured.clone();
    app.state()
        .library_services
        .setup
        .settings
        .store()
        .update_blocking::<LibraryManagement, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.recycle_bin_path = saved;
                Ok(stored)
            },
        )
        .expect("bin saved");
    let admin: String = app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE role = 'admin'",
            [],
            |row| row.get(0),
        )
        .expect("admin id");
    let remove = |path: &str| {
        let track = rig
            .scan_store
            .track_at("music", path)
            .unwrap()
            .expect("track indexed");
        let library = app.state().library.clone();
        let admin = admin.clone();
        tokio::task::spawn_blocking(move || {
            let seen = seen_track(&library, &track);
            Mutations::new(&library).remove_track_now(&track, seen, true, &admin)
        })
    };
    let warning = || async {
        let (status, body) = app
            .call("GET", "/api/v3/settings/library-management", &headers, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["recycle_bin_warning"].clone()
    };
    let accept = |path: &str| {
        let body = json!({ "path": path });
        async move {
            app.call(
                "POST",
                "/api/v3/library/recycle-bin/accept-folder",
                &headers,
                Some(body),
            )
            .await
        }
    };

    remove("Band/LP/01.flac")
        .await
        .expect("removal ran")
        .expect("first track removed");
    assert!(!first.exists());
    assert!(
        bin.join(BIN_MARKER).is_file(),
        "its first use marked the bin"
    );
    assert_eq!(warning().await, json!(null));

    // The share is not mounted: an empty folder is left at its path.
    std::fs::rename(&bin, vault.join("share")).expect("share away");
    std::fs::create_dir(&bin).expect("empty folder");
    let refused = remove("Band/LP/02.flac").await.expect("removal ran");
    let Err(MutationError::Conflict(reason)) = refused else {
        panic!("expected a refusal, got {refused:?}");
    };
    assert_eq!(reason.code, RECYCLE_BIN_UNKNOWN);
    assert!(
        reason
            .message
            .contains("can't tell the recycle bin folder is the one used before"),
        "{reason:?}"
    );
    assert!(second.exists(), "the file stays");
    assert_eq!(std::fs::read_dir(&bin).expect("bin").count(), 0);
    assert!(!music.join(".recycle").exists(), "no other bin stood in");
    let shown = warning().await;
    assert_eq!(shown["accept_folder"], json!(true), "{shown}");

    let (status, body) = accept("/srv/elsewhere").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(std::fs::read_dir(&bin).expect("bin").count(), 0);
    let (status, body) = accept(&configured).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(bin.join(BIN_MARKER).is_file(), "the folder is marked again");
    assert_eq!(warning().await, json!(null));

    remove("Band/LP/02.flac")
        .await
        .expect("removal ran")
        .expect("second track removed");
    assert!(!second.exists());
    assert_eq!(
        std::fs::read_dir(&bin).expect("bin").count(),
        2,
        "the removal's entry and the marker"
    );
    rig.stop().await;
}

/// A `library_management` row that does not decode stops removals with no
/// `.recycle` standing in. The settings page still opens, on a marked seeded
/// view, and saving it replaces the row and lets the removal go.
#[tokio::test]
async fn an_unreadable_section_can_be_repaired_from_the_page() {
    use droppedneedle_library::management::settings::service::LibraryManagementService;
    use droppedneedle_library::removal::{MutationError, Mutations, RECYCLE_BIN_UNKNOWN};

    let (_scratch, library, music) = bare_library("lib-remove-repair").await;
    let file = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let db = library.scan_store.db();
    db.run_sql(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('admin', 'Admin', 'admin', 0)",
    )
    .expect("admin row");
    let store = library.settings.store();
    store
        .replace_stored_for_test(
            "library_management",
            r#"{"profiles":"not a list","recycle_retention_days":365}"#,
        )
        .expect("row broken");

    let refused = Mutations::new(&library).remove_track_now(
        &track,
        seen_track(&library, &track),
        true,
        "admin",
    );
    let Err(MutationError::Conflict(reason)) = refused else {
        panic!("expected a refusal");
    };
    assert_eq!(reason.code, RECYCLE_BIN_UNKNOWN);
    assert!(file.exists());
    assert!(!music.join(".recycle").exists(), "no other bin stood in");

    let service = LibraryManagementService::new(Arc::new(store.clone()));
    let view = service.get_settings().expect("the page opens");
    assert!(view.settings_unreadable);
    assert!(!view.settings.profiles.is_empty(), "a seeded view");
    assert_eq!(
        view.settings.recycle_retention_days, 365,
        "a save never shortens a retention it can still read"
    );
    let saved = service
        .save_settings(view.settings.clone(), &view.settings_revision)
        .expect("the save replaces the row");
    assert!(!saved.settings_unreadable);
    let reread = service.get_settings().unwrap();
    assert!(!reread.settings_unreadable);
    assert_eq!(reread.settings.recycle_retention_days, 365);

    Mutations::new(&library)
        .remove_track_now(&track, seen_track(&library, &track), true, "admin")
        .expect("track removed");
    assert!(!file.exists());
    assert_eq!(
        std::fs::read_dir(music.join(".recycle")).unwrap().count(),
        1
    );
}

/// Removing an album takes its sidecars (the tracks' `.lrc` and `.ttml`
/// lyrics, the folder's art and cue sheet) to the recycle bin with its
/// music and removes the
/// folders that leaves empty, up to the first that still holds music. Put
/// back brings every file home, folders included, and emptying the bin
/// leaves nothing of the removal behind.
#[tokio::test]
async fn an_album_removal_takes_its_sidecars_and_leaves_no_folder_behind() {
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-remove-sidecars").await;
    plant(&music, "Artist/LP/01.flac", "flac_no_tags.flac");
    plant(&music, "Artist/LP/02.flac", "flac_no_tags.flac");
    plant(&music, "Other/EP/01.flac", "flac_no_tags.flac");
    let sidecars = [
        ("Artist/LP/01.lrc", b"[00:01.00]one".as_slice()),
        ("Artist/LP/02.lrc", b"[00:01.00]two".as_slice()),
        ("Artist/LP/01.ttml", b"<tt/>".as_slice()),
        ("Artist/LP/cover.jpg", b"jpeg bytes".as_slice()),
        ("Artist/LP/LP.cue", b"FILE \"01.flac\" WAVE".as_slice()),
    ];
    for (rel, bytes) in sidecars {
        std::fs::write(music.join(rel), bytes).expect("sidecar written");
    }
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let track = library
        .scan_store
        .track_at("music", "Artist/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let album: String = conn
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("album id");
    let mutations = Mutations::new(&library);

    let removed = mutations
        .remove_album(&album, true, true, "admin")
        .expect("album removed");
    assert_eq!(removed.track_ids.len(), 2);
    assert_eq!(removed.recycled.len(), 7, "{:?}", removed.recycled);
    assert!(
        !music.join("Artist").exists(),
        "the emptied album and artist folders are gone"
    );
    assert!(
        music.join("Other/EP/01.flac").is_file(),
        "other music stays"
    );
    let bin = music.join(".recycle");
    assert_eq!(std::fs::read_dir(&bin).expect("bin").count(), 7);

    let removal = removed.removal_id.expect("removal id");
    let missing = mutations
        .put_back(&album, &removal, "admin")
        .expect("album put back");
    assert!(missing.is_empty(), "{missing:?}");
    for (rel, bytes) in sidecars {
        assert_eq!(
            std::fs::read(music.join(rel)).expect("home"),
            bytes,
            "{rel}"
        );
    }
    assert_eq!(availability_of(&conn, &track), "indexed");
    assert_eq!(std::fs::read_dir(&bin).expect("bin").count(), 0);

    let removed = mutations
        .remove_album(&album, true, true, "admin")
        .expect("album removed again");
    assert_eq!(removed.recycled.len(), 7);
    // Emptying takes only copies that landed before now; this test empties
    // in the same millisecond, so it moves the landings back.
    conn.execute(
        "UPDATE library_publish_replacements SET recycled_at = recycled_at - 10000",
        [],
    )
    .expect("the copies reached the bin a little earlier");
    let report = library
        .publishing
        .empty_recycle_bin(library.clock.now_ms() + 1_000, &|| true)
        .expect("the bin empties");
    assert_eq!(report.deleted, 7);
    assert_eq!(std::fs::read_dir(&bin).expect("bin").count(), 0);
    assert!(!music.join("Artist").exists());
    let open: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_publish_replacements WHERE expired_at IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(open, 0, "every copy of the removal left the bin");
}

/// In a folder three albums share, a removal takes only its tracks' own
/// sidecars while music stays: none named like a file another album keeps
/// (`b.lrc` stays with `b.flac` when `b.mp3` goes), and not the folder's
/// art. The last music to go takes the folder's sidecars, and a file no
/// sidecar pattern names stays, with its folder.
#[tokio::test]
async fn a_shared_folder_keeps_its_sidecars_for_the_music_still_there() {
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-remove-shared-folder").await;
    plant(&music, "Mixed/a.flac", "flac_full_01.flac");
    plant(&music, "Mixed/b.flac", "flac_no_tags.flac");
    plant(&music, "Mixed/b.mp3", "mp3_full_01.mp3");
    for rel in ["Mixed/a.lrc", "Mixed/b.lrc", "Mixed/cover.jpg"] {
        std::fs::write(music.join(rel), rel.as_bytes()).expect("sidecar written");
    }
    std::fs::write(music.join("Mixed/notes.txt"), b"mine").expect("note written");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let track_at = |rel: &str| -> String {
        library
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed")
    };
    let album_at = |rel: &str| -> String {
        conn.query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&track_at(rel)],
            |row| row.get(0),
        )
        .expect("album id")
    };
    let [tagged, untagged, mp3] = ["Mixed/a.flac", "Mixed/b.flac", "Mixed/b.mp3"].map(album_at);
    assert!(
        tagged != untagged && untagged != mp3 && tagged != mp3,
        "the folder holds three albums"
    );
    let mutations = Mutations::new(&library);

    let removed = mutations
        .remove_album(&mp3, true, true, "admin")
        .expect("the mp3's album removed");
    assert_eq!(removed.recycled.len(), 1, "{:?}", removed.recycled);
    assert!(
        music.join("Mixed/b.lrc").is_file(),
        "b.lrc stays with b.flac"
    );

    let removed = mutations
        .remove_album(&tagged, true, true, "admin")
        .expect("album removed");
    assert_eq!(removed.recycled.len(), 2, "{:?}", removed.recycled);
    assert!(!music.join("Mixed/a.lrc").exists(), "its lyrics went");
    for rel in ["Mixed/b.flac", "Mixed/b.lrc", "Mixed/cover.jpg"] {
        assert!(music.join(rel).is_file(), "{rel} stays");
    }

    let last = track_at("Mixed/b.flac");
    let removed = mutations
        .remove_track_now(&last, seen_track(&library, &last), true, "admin")
        .expect("last track removed");
    assert_eq!(removed.recycled.len(), 3, "{:?}", removed.recycled);
    assert_eq!(
        std::fs::read_dir(music.join("Mixed"))
            .expect("folder stays")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect::<Vec<_>>(),
        ["notes.txt"],
        "the last track took the folder's sidecars, and a file no pattern names keeps its folder"
    );
}

/// A removed album's download and wanted clean-up is written with the
/// removal itself: when the process stops right after the removal's
/// commit, the clean-up still runs once after the restart.
#[tokio::test]
async fn album_cleanup_survives_a_stop_after_the_removal() {
    use droppedneedle_library::removal::Mutations;

    let rig = Rig::start("lib-remove-cleanup").await;
    let music = rig.app.config.root_app_dir.join("music");
    plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    rig.app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let held = rig.app.config.cache_dir.join("held/01.flac");
    std::fs::create_dir_all(held.parent().expect("held folder")).expect("held folder");
    std::fs::write(&held, b"held").expect("held file");
    rig.scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('{album}', 'musicbrainz', 'rg-gone', 'manual', 0); \
             INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('fan', 'Fan', 'user', 0); \
             INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
             album_title, status, created_at, updated_at) \
             VALUES ('task-old', 'fan', 'rg-gone', 'Band', 'LP', 'failed', 1767225600000, \
             1767225600000); \
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
             release_group_mbid, state, created_at, expires_at) VALUES (1, 'fan', 'download', \
             'album:rg-gone', 'rg-gone', 'held', 1767225600000, 9999999999999); \
             INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, \
             reason, state, created_at) VALUES (1, 'held', '01.flac', '01.flac', 'soulseek', \
             'weak_match', 'held', 1767225600000); \
             INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, \
             user_id, artist_name, album_title, kind, state, created_at, next_check_at) \
             VALUES ('rg-gone', 'rg-gone', 'fan', 'Band', 'LP', 'missing', 'watching', \
             1767225600000, 1767225600000);"
        ))
        .expect("acquisition rows seeded");

    // The library's own call, as a process stopped right after the
    // removal's commit leaves it: nothing after the removal runs.
    let library = rig.app.state().library.clone();
    let removed = tokio::task::spawn_blocking(move || {
        Mutations::new(&library).remove_album(&album, true, true, "admin")
    })
    .await
    .expect("removal ran")
    .expect("album removed");
    assert_eq!(removed.track_ids, vec![track]);
    let rig = rig.restart().await;

    let db = rig.scan_store.db().clone();
    let held_path = held.clone();
    rig.app
        .until("the removed album's clean-up", || {
            let db = db.clone();
            let held = held_path.clone();
            async move {
                let cleaned = db
                    .query_i64(
                        "SELECT (SELECT status = 'cancelled' FROM download_tasks \
                         WHERE id = 'task-old') \
                         AND (SELECT COUNT(*) FROM acquire_held_files \
                              WHERE state = 'held') = 0 \
                         AND (SELECT state = 'stopped' FROM wanted_watches) \
                         AND (SELECT COUNT(*) FROM durable_jobs \
                              WHERE kind = 'library.album_removed' AND state = 'done') = 1",
                    )
                    .ok()?;
                (cleaned == 1 && !held.exists()).then_some(())
            }
        })
        .await;
    assert_eq!(
        db.query_i64("SELECT COUNT(*) FROM durable_jobs WHERE kind = 'library.album_removed'")
            .expect("count"),
        1,
        "one clean-up for one removal"
    );
    rig.stop().await;
}

/// An upgrade of three tracks where two new files are held, one because
/// another file sits where it would go and one because a file whose name
/// differs only in case sits beside it: the imported file's old copy goes
/// to the recycle bin, and each held file's old copy stays where it is,
/// still listed.
#[tokio::test]
async fn an_upgrade_held_for_one_file_keeps_that_files_old_copy() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let (scratch, library, music) = bare_library("lib-upgrade-held").await;
    std::fs::create_dir_all(&music).expect("music folder");
    add_music_root(&library, &music).await;
    let track = |n: u32| ReleaseTrack {
        id: format!("{n}0000000-0000-4000-8000-00000000000b"),
        recording_id: format!("{n}0000000-0000-4000-8000-00000000000c"),
        title: format!("Song {n}"),
        disc: 1,
        position: n,
        absolute_position: n,
        ..ReleaseTrack::default()
    };
    let release = Release {
        id: "10000000-0000-4000-8000-00000000000d".to_owned(),
        release_group_id: "10000000-0000-4000-8000-00000000000e".to_owned(),
        title: "Upgraded".to_owned(),
        artists: vec![CreditedArtist {
            id: "10000000-0000-4000-8000-00000000000a".to_owned(),
            name: "The Band".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: vec![track(1), track(2), track(3)],
        ..Release::default()
    };
    let import = |task: &str, fixture: &str, replaces: [Vec<String>; 3]| {
        let files = replaces
            .into_iter()
            .enumerate()
            .map(|(index, replaces)| {
                let source = scratch
                    .to_path_buf()
                    .join(format!("incoming/{task}/{index}-{fixture}"));
                std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
                std::fs::copy(fixtures_dir().join(fixture), &source).expect("download planted");
                ImportSource {
                    path: source,
                    track: index,
                    replaces,
                    set_aside: false,
                }
            })
            .collect();
        library
            .imports
            .import_download_joined(
                &DownloadImport {
                    task_id: task.to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release: release.clone(),
                    files,
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
            )
            .expect("imported")
    };
    let relative = |path: &Path| {
        path.strip_prefix(&music)
            .expect("under the root")
            .to_string_lossy()
            .into_owned()
    };
    let first = import(
        "task-mp3",
        "management_full.mp3",
        [Vec::new(), Vec::new(), Vec::new()],
    );
    let old_a = relative(&first.paths[0]);
    let old_b = relative(&first.paths[1]);
    let old_c = relative(&first.paths[2]);
    let (track_a, track_b, track_c) = (
        indexed_at(&library, &old_a),
        indexed_at(&library, &old_b),
        indexed_at(&library, &old_c),
    );
    let old_b_bytes = std::fs::read(music.join(&old_b)).expect("old copy");
    let old_c_bytes = std::fs::read(music.join(&old_c)).expect("old copy");
    // Another file already sits where B's new file would go, and one whose
    // name differs only in case sits beside where C's would go.
    let taken = music.join(old_b.replace(".mp3", ".flac"));
    std::fs::write(&taken, b"someone else's file").expect("planted");
    let c_new = music.join(old_c.replace(".mp3", ".flac"));
    let folded = c_new.with_file_name(
        c_new
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .to_uppercase(),
    );
    std::fs::write(&folded, b"someone else's file").expect("planted");

    let second = import(
        "task-flac",
        "flac_full_02.flac",
        [
            vec![track_a.clone()],
            vec![track_b.clone()],
            vec![track_c.clone()],
        ],
    );
    let held: Vec<usize> = second.skipped.iter().map(|(index, _)| *index).collect();
    assert_eq!(held, [1, 2], "{:?}", second.skipped);
    assert!(second.blocked.is_empty(), "{:?}", second.blocked);
    let db = scratch_db(&scratch);
    let availability = |id: &str| -> String {
        db.query_row(
            "SELECT availability FROM local_tracks WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .expect("track row")
    };
    assert!(!music.join(&old_a).exists(), "A's old copy left");
    assert_eq!(availability(&track_a), "missing");
    assert_eq!(
        std::fs::read(music.join(&old_b)).expect("B's old copy"),
        old_b_bytes,
        "the held file's old copy stays"
    );
    assert_eq!(availability(&track_b), "indexed");
    assert_eq!(
        std::fs::read(music.join(&old_c)).expect("C's old copy"),
        old_c_bytes,
        "the held file's old copy stays"
    );
    assert_eq!(availability(&track_c), "indexed");
    assert!(!c_new.exists(), "C's new file is not placed");
    assert_eq!(
        std::fs::read(&taken).expect("the file in the way"),
        b"someone else's file"
    );
    let binned: Vec<PathBuf> = walk_files(&music.join(".recycle"));
    assert_eq!(
        binned.len(),
        1,
        "only A's old copy is in the bin: {binned:?}"
    );
}

/// A track an upgrade replaces that comes back into the library between
/// the plan and the publish lock is never left beside the new file: the
/// import is refused as changed, and planned again it replaces that copy.
#[tokio::test]
async fn an_upgrade_plans_again_when_a_replaced_track_comes_back() {
    use droppedneedle_library::import::{DownloadImport, ImportError, ImportOrigin, ImportSource};

    let (scratch, library, music) = bare_library("lib-upgrade-back").await;
    std::fs::create_dir_all(&music).expect("music folder");
    add_music_root(&library, &music).await;
    let release = Release {
        id: "20000000-0000-4000-8000-00000000000d".to_owned(),
        release_group_id: "20000000-0000-4000-8000-00000000000e".to_owned(),
        title: "Came Back".to_owned(),
        artists: vec![CreditedArtist {
            id: "20000000-0000-4000-8000-00000000000a".to_owned(),
            name: "The Band".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: vec![ReleaseTrack {
            id: "20000000-0000-4000-8000-00000000000b".to_owned(),
            recording_id: "20000000-0000-4000-8000-00000000000c".to_owned(),
            title: "Song".to_owned(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    let import = |task: &str, fixture: &str, replaces: Vec<String>| {
        let source = scratch
            .to_path_buf()
            .join(format!("incoming/{task}/{fixture}"));
        std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
        std::fs::copy(fixtures_dir().join(fixture), &source).expect("download planted");
        DownloadImport {
            task_id: task.to_owned(),
            origin: ImportOrigin::Download,
            staging: None,
            release: release.clone(),
            files: vec![ImportSource {
                path: source,
                track: 0,
                replaces,
                set_aside: false,
            }],
            extras: Vec::new(),
            actor: None,
            holders: Vec::new(),
            require_tag_write: false,
        }
    };
    let first = library
        .imports
        .import_download_joined(&import("task-mp3", "management_full.mp3", Vec::new()), None)
        .expect("imported");
    let old = first.paths[0]
        .strip_prefix(&music)
        .expect("under the root")
        .to_string_lossy()
        .into_owned();
    let track = indexed_at(&library, &old);
    let db = scratch_db(&scratch);
    let set = |availability: &str| {
        db.execute(
            "UPDATE local_tracks SET availability = ?2 WHERE id = ?1",
            [track.as_str(), availability],
        )
        .expect("availability set");
    };
    set("missing");

    // The plan reads the track as missing; it is back before the lock.
    let upgrade = import("task-flac", "flac_full_02.flac", vec![track.clone()]);
    let came_back = std::cell::Cell::new(false);
    let refused = library
        .imports
        .import_download_from(&upgrade, None, &|path| {
            if !came_back.replace(true) {
                set("indexed");
            }
            std::fs::File::open(path)
        })
        .expect_err("the import is planned again");
    assert!(
        matches!(refused, ImportError::LibraryChanged(_)),
        "{refused:?}"
    );
    let new = music.join(old.replace(".mp3", ".flac"));
    assert!(!new.exists(), "the new file is not placed");
    assert!(music.join(&old).exists(), "the old copy stays");

    let landed = library
        .imports
        .import_download_joined(&upgrade, None)
        .expect("imported on the next plan");
    assert_eq!(landed.paths, std::slice::from_ref(&new));
    assert!(!music.join(&old).exists(), "the old copy left");
    let availability: String = db
        .query_row(
            "SELECT availability FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("track row");
    assert_eq!(availability, "missing");
}

/// "Put back" never replaces a file that now sits where the removed one
/// was: it is refused, the newer file is untouched and the removed file
/// stays in the recycle bin, where a later "Put back" finds it once the
/// path is free. A file that lands after the put-back checked the place is
/// refused by the placing call itself: nothing is put back and the undo
/// is not spent.
#[tokio::test]
async fn put_back_never_replaces_a_file_in_its_place() {
    use droppedneedle_library::removal::{MutationError, Mutations};

    let case = "there before the check";
    let (scratch, library, music) = bare_library("lib-put-back").await;
    let original = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    let removed_bytes = std::fs::read(&original).expect("removed file reads");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let album: String =
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db opens")
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("album id");
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");

    let action = Mutations::new(&library)
        .recycle_album_files(&album, std::slice::from_ref(&track), "admin")
        .expect("file recycled")
        .removal_id
        .expect("removal id");
    let recycled = walk_files(&music.join(".recycle"));
    assert_eq!(recycled.len(), 1, "{case}: one file in the bin");
    plant(&music, "Band/LP/01.flac", "flac_full_02.flac");
    let newer_bytes = std::fs::read(&original).expect("newer file reads");
    assert_ne!(newer_bytes, removed_bytes, "{case}");

    let refused = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(
        matches!(
            &refused,
            Err(MutationError::Conflict(reason)) if reason.code == "RESTORE_PATH_OCCUPIED"
        ),
        "{case}: {refused:?}"
    );
    drain_scans(&library).await;
    assert_eq!(
        std::fs::read(&original).expect("newer file reads"),
        newer_bytes,
        "{case}: the newer file is untouched"
    );
    assert_eq!(
        std::fs::read(&recycled[0]).expect("recycled copy reads"),
        removed_bytes,
        "{case}: the removed file is still in the bin"
    );

    std::fs::remove_file(&original).expect("newer file moved away");
    let missing = Mutations::new(&library)
        .put_back(&album, &action, "admin")
        .expect("put back once the path is free");
    assert!(missing.is_empty(), "{case}: {missing:?}");
    assert_eq!(
        std::fs::read(&original).expect("restored file reads"),
        removed_bytes,
        "{case}"
    );
    assert_eq!(
        library
            .scan_store
            .track_at("music", "Band/LP/01.flac")
            .unwrap()
            .as_deref(),
        Some(track.as_str()),
        "{case}: the track is listed again at once, under its own id"
    );

    let case = "lands after the check";
    let (scratch, library, music) = bare_library("lib-put-back-late").await;
    plant(&music, "Late/01.flac", "flac_no_tags.flac");
    plant(&music, "Late/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, tracks, paths, action) = removed_extras(&library, &music, &conn, "Late");
    let binned = walk_files(&music.join(".recycle"));
    assert_eq!(binned.len(), 2, "{case}");

    library.publishing.set_publish_hooks(
        Some(Box::new(|dest| {
            std::fs::write(dest, b"someone else's file").expect("planted");
        })),
        None,
    );
    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    library.publishing.set_publish_hooks(None, None);
    assert!(
        matches!(
            &answer,
            Err(MutationError::Conflict(reason)) if reason.code == "RESTORE_PATH_OCCUPIED"
        ),
        "{case}: {answer:?}"
    );
    assert_eq!(
        std::fs::read(&paths[0]).expect("the file in the way"),
        b"someone else's file",
        "{case}"
    );
    assert!(!paths[1].exists(), "{case}: nothing more was placed");
    assert_eq!(
        walk_files(&music.join(".recycle")),
        binned,
        "{case}: the copies stay"
    );
    for track in &tracks {
        assert_eq!(availability_of(&conn, track), "missing", "{case}");
    }
    assert_eq!(
        restored_actions(&conn, &album),
        0,
        "{case}: the undo is not spent"
    );
    assert!(no_hidden_files(&music.join("Late")), "{case}");
}

/// A removal stopped at any step of its write ends, once recovery has
/// run, with each file in the recycle bin and its track missing, or at
/// home with its track listed: never one without the other. So does
/// Remove extras, whose undo record exists exactly when its tracks left.
/// A removal whose tracks change while it waits for recovery is put back.
#[tokio::test]
async fn a_stopped_removal_keeps_each_file_with_its_track() {
    use droppedneedle_library::publish::CrashPoint;
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-remove-stopped").await;
    // (where it stops, Remove extras, the rows change before recovery)
    let mut cases: Vec<(CrashPoint, bool, bool)> = CrashPoint::all()
        .into_iter()
        .flat_map(|point| [(point, false, false), (point, true, false)])
        .collect();
    cases.push((CrashPoint::BeforeCatalogCommit, false, true));
    // Untagged files group by folder: one album per case.
    for index in 0..cases.len() {
        plant(&music, &format!("Case{index}/01.flac"), "flac_no_tags.flac");
        plant(&music, &format!("Case{index}/02.flac"), "flac_no_tags.flac");
    }
    add_music_root(&library, &music).await;
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
    let conn = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let availability = |track: &str| -> String {
        conn.query_row(
            "SELECT availability FROM local_tracks WHERE id = ?1",
            [track],
            |row| row.get(0),
        )
        .expect("track row")
    };
    let bin = music.join(".recycle");

    for (index, (point, extras, rows_change)) in cases.into_iter().enumerate() {
        let case = format!("case {index} ({point:?}, extras {extras})");
        let paths: Vec<PathBuf> = ["01.flac", "02.flac"]
            .iter()
            .map(|name| music.join(format!("Case{index}/{name}")))
            .collect();
        let tracks: Vec<String> = ["01.flac", "02.flac"]
            .iter()
            .map(|name| {
                library
                    .scan_store
                    .track_at("music", &format!("Case{index}/{name}"))
                    .unwrap()
                    .expect("track indexed")
            })
            .collect();
        let album: String = conn
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&tracks[0]],
                |row| row.get(0),
            )
            .expect("album id");
        let on_album: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1",
                [&album],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(on_album, 2, "{case}: one album per folder");
        let binned_before = walk_files(&bin).len();

        library.publishing.arm_publish_crash(Some(point));
        let mutations = Mutations::new(&library);
        let answer = if extras {
            mutations
                .recycle_album_files(&album, &tracks, "admin")
                .map(|_| ())
        } else {
            mutations
                .remove_album(&album, true, true, "admin")
                .map(|_| ())
        };
        library.publishing.arm_publish_crash(None);
        let committed = matches!(
            point,
            CrashPoint::AfterCatalogCommit | CrashPoint::DuringCleanup
        );
        assert_eq!(
            answer.is_ok(),
            committed,
            "{case}: only a removal that committed answers that it removed: {answer:?}"
        );
        if rows_change {
            conn.execute(
                "UPDATE local_tracks SET stat_revision = 'changed' WHERE id = ?1",
                [&tracks[0]],
            )
            .expect("row changes");
        }
        library.publishing.publish_tick().expect("recovery runs");

        let mut gone = 0;
        for (path, track) in paths.iter().zip(&tracks) {
            let home = path.exists();
            let listed = availability(track) == "indexed";
            assert_eq!(home, listed, "{case}: {} and its track", path.display());
            if !home {
                gone += 1;
            }
        }
        assert_eq!(
            walk_files(&bin).len() - binned_before,
            gone,
            "{case}: every file that left is in the bin"
        );
        assert!(
            walk_files(&music.join(format!("Case{index}")))
                .iter()
                .all(|path| path.file_name().is_some_and(|name| {
                    !name
                        .to_string_lossy()
                        .starts_with(".droppedneedle-management-")
                })),
            "{case}: no hidden copy is left"
        );
        let expected_gone = if rows_change { 0 } else { 2 };
        assert_eq!(gone, expected_gone, "{case}");
        let listed = Mutations::new(&library)
            .album_removals(&album)
            .expect("removals read");
        assert_eq!(
            listed.len(),
            usize::from(gone == 2),
            "{case}: the removal is offered for Put back exactly when it took the files"
        );
    }
}

/// An album renamed, or with one track swapped for another, after its
/// removal was checked but before the removal commits is refused in that
/// commit, whether a person or a batch asked: nothing moves and every track
/// stays listed.
#[tokio::test]
async fn an_album_that_changes_before_its_removal_commits_keeps_its_files() {
    use droppedneedle_library::removal::{MutationError, Mutations, SeenAlbum};

    let (scratch, library, music) = bare_library("lib-remove-window").await;
    let files = [
        plant(&music, "Kept/01.flac", "flac_no_tags.flac"),
        plant(&music, "Kept/02.flac", "flac_no_tags.flac"),
        plant(&music, "Other/01.flac", "flac_no_tags.flac"),
    ];
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let track = |rel: &str| {
        library
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed")
    };
    let (kept, leaving, joining) = (
        track("Kept/01.flac"),
        track("Kept/02.flac"),
        track("Other/01.flac"),
    );
    let album_of = |track: &str| -> String {
        conn.query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [track],
            |row| row.get(0),
        )
        .expect("album id")
    };
    let (album, other) = (album_of(&kept), album_of(&joining));
    assert_ne!(album, other);
    let seen_now = || -> SeenAlbum {
        conn.query_row(
            "SELECT row_revision, listing_revision FROM local_albums WHERE id = ?1",
            [&album],
            |row| {
                Ok(SeenAlbum {
                    revision: row.get(0)?,
                    listing_revision: row.get(1)?,
                })
            },
        )
        .expect("album revisions")
    };
    let seen = seen_now();

    let renamed = format!("UPDATE local_albums SET title = 'Renamed' WHERE id = '{album}'");
    let swapped = format!(
        "UPDATE local_tracks SET local_album_id = CASE id WHEN '{leaving}' THEN '{other}' \
         ELSE '{album}' END WHERE id IN ('{leaving}', '{joining}')"
    );
    for (case, change, person) in [
        ("renamed, a person asked", renamed, true),
        ("a track swapped, a batch asked", swapped, false),
    ] {
        let writer = std::sync::Mutex::new(scratch_db(&scratch));
        library.publishing.set_publish_hooks(
            None,
            Some(Box::new(move |_| {
                writer
                    .lock()
                    .unwrap()
                    .execute_batch(&change)
                    .expect("rows changed");
            })),
        );
        let mutations = Mutations::new(&library);
        let answer = if person {
            mutations.remove_album_now(&album, seen, true, true, "admin")
        } else {
            mutations.remove_album(&album, true, true, "admin")
        };
        library.publishing.set_publish_hooks(None, None);
        let code = if person {
            "STALE_REVISION"
        } else {
            "REMOVAL_CHANGED"
        };
        assert!(
            matches!(&answer, Err(MutationError::Conflict(reason)) if reason.code == code),
            "{case}: {answer:?}"
        );
        assert!(
            files.iter().all(|file| file.exists()),
            "{case}: a file moved"
        );
        for track in [&kept, &leaving, &joining] {
            assert_eq!(availability_of(&conn, track), "indexed", "{case}");
        }
        assert!(no_hidden_files(&music), "{case}");
    }

    // One track in and one out before the person asked keeps the count and
    // the row revision, but moves the listing revision they saw.
    let shown = seen_now();
    conn.execute_batch(&format!(
        "UPDATE local_tracks SET local_album_id = CASE id WHEN '{joining}' THEN '{other}' \
         ELSE '{album}' END WHERE id IN ('{leaving}', '{joining}')"
    ))
    .expect("tracks swapped");
    assert_eq!(seen_now().revision, shown.revision);
    let answer = Mutations::new(&library).remove_album_now(&album, shown, true, true, "admin");
    assert!(
        matches!(&answer, Err(MutationError::Conflict(reason)) if reason.code == "STALE_REVISION"),
        "swapped before the request: {answer:?}"
    );
    assert!(files.iter().all(|file| file.exists()), "a file moved");
}

/// One album of two untagged files per folder `Case{index}`, every file
/// taken out by Remove extras. Answers the album, its tracks, their
/// paths and the undo's action id.
fn removed_extras(
    library: &LibrarySetup,
    music: &Path,
    conn: &rusqlite::Connection,
    folder: &str,
) -> (String, Vec<String>, Vec<PathBuf>, String) {
    use droppedneedle_library::removal::Mutations;

    let names = ["01.flac", "02.flac"];
    let paths: Vec<PathBuf> = names
        .iter()
        .map(|name| music.join(format!("{folder}/{name}")))
        .collect();
    let tracks: Vec<String> = names
        .iter()
        .map(|name| {
            library
                .scan_store
                .track_at("music", &format!("{folder}/{name}"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album: String = conn
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&tracks[0]],
            |row| row.get(0),
        )
        .expect("album id");
    let action = Mutations::new(library)
        .recycle_album_files(&album, &tracks, "admin")
        .expect("files recycled")
        .removal_id
        .expect("removal id");
    (album, tracks, paths, action)
}

fn restored_actions(conn: &rusqlite::Connection, album: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM library_catalog_actions \
         WHERE action_kind = 'files_put_back' AND local_album_id = ?1",
        [album],
        |row| row.get(0),
    )
    .expect("count")
}

/// A removed album's page offers its removal while the files are in the
/// recycle bin. Putting it back lists every track again under its own id
/// on the same album, with its plays and favourites, and the removal is
/// offered no more. A removal whose copies the bin's expiry deleted is
/// not offered, and putting it back changes nothing.
#[tokio::test]
async fn a_removed_album_is_put_back_from_its_page() {
    use droppedneedle_library::removal::{MutationError, Mutations, RemovalKind};

    let (scratch, library, music) = bare_library("lib-put-back-album").await;
    plant(&music, "Back/01.flac", "flac_no_tags.flac");
    plant(&music, "Back/02.flac", "flac_no_tags.flac");
    plant(&music, "Gone/01.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let track_at = |rel: &str| -> String {
        library
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed")
    };
    let album_of = |track: &str| -> String {
        conn.query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [track],
            |row| row.get(0),
        )
        .expect("album id")
    };
    let rels = ["Back/01.flac", "Back/02.flac"];
    let tracks: Vec<String> = rels.iter().map(|rel| track_at(rel)).collect();
    let album = album_of(&tracks[0]);
    conn.execute_batch(&format!(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('admin', 'track', '{track}', 0), ('admin', 'album', '{album}', 0); \
         INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
         artist_name, played_at) VALUES ('play-1', 'admin', '{track}', 'Song', 'Artist', \
         1767225600000);",
        track = tracks[0]
    ))
    .expect("favourites and a play");
    let mutations = Mutations::new(&library);

    let removal = mutations
        .remove_album(&album, true, true, "admin")
        .expect("album removed")
        .removal_id
        .expect("removal id");
    let listed = mutations.album_removals(&album).expect("removals read");
    assert_eq!(listed.len(), 1, "the removal is offered: {listed:?}");
    assert_eq!(
        (
            listed[0].id.as_str(),
            listed[0].kind,
            listed[0].files,
            listed[0].held
        ),
        (removal.as_str(), RemovalKind::Album, 2, false)
    );

    let missing = mutations
        .put_back(&album, &removal, "admin")
        .expect("album put back");
    assert!(missing.is_empty(), "{missing:?}");
    for (track, rel) in tracks.iter().zip(rels) {
        assert!(music.join(rel).is_file(), "{rel} is home");
        assert_eq!(&track_at(rel), track, "{rel} keeps its track id");
        assert_eq!(availability_of(&conn, track), "indexed");
        assert_eq!(album_of(track), album, "{rel} is on its album again");
    }
    let kept: i64 = conn
        .query_row(
            &format!(
                "SELECT (SELECT COUNT(*) FROM catalog_user_favorites \
                 WHERE (item_kind = 'track' AND item_id = '{track}') \
                 OR (item_kind = 'album' AND item_id = '{album}')) \
                 + (SELECT COUNT(*) FROM library_play_history \
                 WHERE id = 'play-1' AND local_track_id = '{track}') \
                 + (SELECT has_indexed_track FROM local_albums WHERE id = '{album}')",
                track = tracks[0]
            ),
            [],
            |row| row.get(0),
        )
        .expect("counts");
    assert_eq!(
        kept, 4,
        "favourites, the play and the album's files are back"
    );
    assert!(
        mutations
            .album_removals(&album)
            .expect("removals read")
            .is_empty(),
        "a removal put back is offered no more"
    );

    let gone_track = track_at("Gone/01.flac");
    let gone_album = album_of(&gone_track);
    let gone = mutations
        .remove_album(&gone_album, true, true, "admin")
        .expect("album removed")
        .removal_id
        .expect("removal id");
    assert_eq!(
        mutations.album_removals(&gone_album).expect("read").len(),
        1
    );
    conn.execute(
        "UPDATE library_publish_replacements SET recycled_at = recycled_at - 40 * 86400000 \
         WHERE replaced_track_id = ?1",
        [&gone_track],
    )
    .expect("copy ages past the retention");
    library
        .publishing
        .recycle_expiry_tick(&|| true)
        .expect("expiry runs");
    assert!(
        mutations
            .album_removals(&gone_album)
            .expect("removals read")
            .is_empty(),
        "an expired copy is not offered"
    );
    let refused = mutations.put_back(&gone_album, &gone, "admin");
    assert!(
        matches!(
            &refused,
            Err(MutationError::Conflict(reason)) if reason.code == "RECYCLED_FILES_GONE"
        ),
        "{refused:?}"
    );
    assert_eq!(availability_of(&conn, &gone_track), "missing");
}

/// A plugin's file that reaches placement past its deadline, or after the
/// caller stopped waiting, is never placed: the write answers busy or
/// cancelled and the library folder is as it was, with no folder made for
/// it left behind.
#[tokio::test]
async fn a_plugin_write_past_its_budget_is_never_placed() {
    use droppedneedle_library::publish::session::PluginFileRefusal;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let (_scratch, library, music) = bare_library("lib-plugin-budget").await;
    plant(&music, "Kept/01.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    let before = snapshot_tree(&music);
    for (case, late) in [
        ("past the deadline", true),
        ("caller stopped waiting", false),
    ] {
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let deadline = if late {
            Instant::now() + Duration::from_millis(5)
        } else {
            Instant::now() + Duration::from_secs(30)
        };
        library.publishing.set_publish_hooks(
            Some(Box::new(move |_: &Path| {
                if late {
                    if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                        std::thread::sleep(remaining + Duration::from_millis(1));
                    }
                } else {
                    flag.store(true, Ordering::SeqCst);
                }
            })),
            None,
        );
        let added = library.core.add_plugin_file(
            "notes",
            "plugin/late.txt",
            b"hello".to_vec(),
            deadline,
            &cancelled,
            &|_, _| Ok(true),
            &|_, _, _| Ok(()),
        );
        library.publishing.set_publish_hooks(None, None);
        match (late, &added) {
            (true, Err(PluginFileRefusal::Busy)) | (false, Err(PluginFileRefusal::Cancelled)) => {}
            _ => panic!("{case}: {added:?}"),
        }
        assert_eq!(snapshot_tree(&music), before, "{case}: nothing was placed");
        assert!(!music.join("plugin").exists(), "{case}: no folder left");
    }
}

/// While the library-wide switch is off nothing writes to a library
/// folder: removing an album to the recycle bin, putting one back and a
/// plugin's new file are refused with the library-off 409 and leave the
/// files where they are, and a finished download waits as it does for a
/// missing folder. Once the library is back on the same download goes in.
#[tokio::test]
async fn a_switched_off_library_takes_no_file_changes() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
    use droppedneedle_library::import::{DownloadImport, ImportError, ImportOrigin, ImportSource};
    use droppedneedle_library::publish::session::PluginFileRefusal;
    use droppedneedle_library::removal::{MutationError, Mutations};

    let (scratch, library, music) = bare_library("lib-switched-off").await;
    plant(&music, "Kept/01.flac", "flac_no_tags.flac");
    plant(&music, "Binned/01.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let album_at = |rel: &str| -> String {
        let track = indexed_at(&library, rel);
        conn.query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("album id")
    };
    let (kept, binned) = (album_at("Kept/01.flac"), album_at("Binned/01.flac"));
    let mutations = Mutations::new(&library);
    let removal = mutations
        .remove_album(&binned, true, true, "admin")
        .expect("removed while on")
        .removal_id
        .expect("removal id");
    let switch = |on: bool| {
        library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut settings = stored.into_inner();
                settings.enabled = on;
                Ok(settings)
            })
            .expect("library switch saved");
        library.core.refresh_registry();
    };
    fn library_off<T: std::fmt::Debug>(result: Result<T, MutationError>) {
        match result {
            Err(MutationError::Conflict(reason)) => {
                assert_eq!(reason.code, "CONFLICT");
                assert!(reason.message.contains("switched off"), "{reason:?}");
            }
            other => panic!("expected the library-off refusal, got {other:?}"),
        }
    }
    let release = Release {
        id: "20000000-0000-4000-8000-00000000000d".to_owned(),
        release_group_id: "20000000-0000-4000-8000-00000000000e".to_owned(),
        title: "Landed".to_owned(),
        artists: vec![CreditedArtist {
            id: "20000000-0000-4000-8000-00000000000a".to_owned(),
            name: "The Band".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: vec![ReleaseTrack {
            id: "20000000-0000-4000-8000-00000000000b".to_owned(),
            recording_id: "20000000-0000-4000-8000-00000000000c".to_owned(),
            title: "Song".to_owned(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    let download = scratch.join("incoming/task-off/01.mp3");
    std::fs::create_dir_all(download.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join("management_full.mp3"), &download).expect("download");
    let land = || {
        library.imports.import_download_joined(
            &DownloadImport {
                task_id: "task-off".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release: release.clone(),
                files: vec![ImportSource {
                    path: download.clone(),
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
    };
    let before = snapshot_tree(&music);

    switch(false);
    library_off(mutations.remove_album(&kept, true, true, "admin"));
    library_off(mutations.put_back(&binned, &removal, "admin"));
    let added = library.core.add_plugin_file(
        "notes",
        "plugin/new.txt",
        b"hello".to_vec(),
        std::time::Instant::now() + std::time::Duration::from_secs(5),
        &Arc::new(std::sync::atomic::AtomicBool::new(false)),
        &|_, _| Ok(true),
        &|_, _, _| Ok(()),
    );
    match added {
        Err(PluginFileRefusal::FolderUnusable(why)) => assert!(why.contains("switched off")),
        other => panic!("expected the library-off refusal, got {other:?}"),
    }
    match land() {
        Err(ImportError::LibraryOff) => {}
        other => panic!("a landing while off waits, got {other:?}"),
    }
    assert_eq!(snapshot_tree(&music), before, "nothing was written");
    assert!(download.is_file(), "the download waits where it is");
    assert_eq!(
        mutations.album_removals(&binned).expect("removals").len(),
        1,
        "the removal can still be put back"
    );

    switch(true);
    let landed = land().expect("the waiting download goes in once the library is on");
    assert_eq!(landed.paths.len(), 1);
    assert!(landed.paths[0].starts_with(&music) && landed.paths[0].is_file());
}

/// A removed track's copy in the bin, and its row.
fn copy_of(conn: &rusqlite::Connection, track: &str) -> (PathBuf, String) {
    conn.query_row(
        "SELECT recycle_to, journal_id FROM library_publish_replacements \
         WHERE replaced_track_id = ?1",
        [track],
        |row| Ok((PathBuf::from(row.get::<_, String>(0)?), row.get(1)?)),
    )
    .expect("a copy in the bin")
}

/// Whether row `journal_id`'s copy is marked as having left the bin.
fn left_bin(conn: &rusqlite::Connection, journal_id: &str) -> bool {
    conn.query_row(
        "SELECT expired_at IS NOT NULL FROM library_publish_replacements WHERE journal_id = ?1",
        [journal_id],
        |row| row.get(0),
    )
    .expect("row")
}

/// Expiry deletes on Library Management's retention, and while that retention
/// does not read, or is out of range, it deletes nothing rather than use a
/// default.
#[tokio::test]
async fn expiry_waits_on_a_retention_that_does_not_read() {
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-retention-waits").await;
    plant(&music, "A/01.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let track = library
        .scan_store
        .track_at("music", "A/01.flac")
        .unwrap()
        .expect("track indexed");
    Mutations::new(&library)
        .remove_track_now(&track, seen_track(&library, &track), true, "admin")
        .expect("track removed");
    let (copy, row) = copy_of(&conn, &track);
    conn.execute(
        "UPDATE library_publish_replacements SET recycled_at = recycled_at - 40 * 86400000",
        [],
    )
    .expect("the copy is 40 days old");
    let tick_with = |stored: &str| {
        library
            .settings
            .store()
            .replace_stored_for_test("library_management", stored)
            .expect("row stored");
        library
            .publishing
            .recycle_expiry_tick(&|| true)
            .expect("expiry runs");
    };

    for stored in [
        r#"{"recycle_retention_days":"soon"}"#,
        r#"{"recycle_retention_days":0}"#,
        r#"{"recycle_retention_days":50}"#,
    ] {
        tick_with(stored);
        assert!(copy.exists(), "{stored} keeps the copy");
        assert!(!left_bin(&conn, &row), "{stored} keeps the row");
    }
    tick_with(r#"{"recycle_retention_days":30}"#);
    assert!(!copy.exists(), "past the retention it goes");
    assert!(left_bin(&conn, &row));
}

/// Emptying the bin deletes, however young, every copy that reached it
/// before the moment its count was read and still holds the removed
/// bytes, and marks its row. A copy changed in the bin is kept and named,
/// the copies a put-back not done is using stay (its sidecar's holding no
/// other removal's), and a removal made after that moment is untouched.
#[tokio::test]
async fn emptying_the_bin_deletes_unchanged_copies_and_keeps_the_rest() {
    use droppedneedle_library::publish::CrashPoint;
    use droppedneedle_library::publish::expiry::KeptWhy;
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-empty-bin").await;
    for folder in ["A", "B", "C", "D"] {
        plant(&music, &format!("{folder}/01.flac"), "flac_no_tags.flac");
    }
    for folder in ["A", "C"] {
        std::fs::write(music.join(format!("{folder}/cover.jpg")), b"jpeg bytes")
            .expect("cover written");
    }
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let mutations = Mutations::new(&library);
    let remove = |folder: &str| -> (String, String, String) {
        let track = library
            .scan_store
            .track_at("music", &format!("{folder}/01.flac"))
            .unwrap()
            .expect("track indexed");
        let album: String = conn
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("album");
        let removed = mutations
            .remove_album(&album, true, true, "admin")
            .expect("album removed");
        (track, album, removed.removal_id.expect("removal id"))
    };
    let cover_of = |folder: &str| -> (PathBuf, String) {
        conn.query_row(
            "SELECT r.recycle_to, r.journal_id FROM library_publish_replacements r \
             JOIN library_publish_journal j ON j.id = r.journal_id WHERE j.dest_rel = ?1",
            [format!("{folder}/cover.jpg")],
            |row| Ok((PathBuf::from(row.get::<_, String>(0)?), row.get(1)?)),
        )
        .expect("a cover in the bin")
    };
    let [(a, ..), (b, ..), (c, c_album, c_removal)] = ["A", "B", "C"].map(&remove);
    let (a_copy, a_row) = copy_of(&conn, &a);
    let (a_cover, a_cover_row) = cover_of("A");
    let (b_copy, b_row) = copy_of(&conn, &b);
    let (c_copy, c_row) = copy_of(&conn, &c);
    let (c_cover, c_cover_row) = cover_of("C");
    let a_size = std::fs::metadata(&a_copy).expect("copy").len();
    std::fs::write(&b_copy, b"changed in the bin").expect("copy changes");
    library
        .publishing
        .arm_publish_crash(Some(CrashPoint::AfterStage));
    let stopped = mutations.put_back(&c_album, &c_removal, "admin");
    library.publishing.arm_publish_crash(None);
    assert!(stopped.is_err(), "C's put-back stops with its files staged");
    conn.execute(
        "UPDATE library_publish_replacements SET recycled_at = recycled_at - 10000",
        [],
    )
    .expect("the copies reached the bin a little earlier");
    let before = library.clock.now_ms();
    let (d, ..) = remove("D");
    let (d_copy, d_row) = copy_of(&conn, &d);

    let report = library
        .publishing
        .empty_recycle_bin(before, &|| true)
        .expect("the bin empties");

    assert!(report.finished);
    assert!(!a_copy.exists(), "an unchanged copy goes");
    assert!(left_bin(&conn, &a_row));
    assert!(!a_cover.exists(), "a sidecar no put-back uses goes");
    assert!(left_bin(&conn, &a_cover_row));
    assert_eq!(
        (report.deleted, report.deleted_bytes),
        (2, a_size + b"jpeg bytes".len() as u64)
    );
    assert_eq!(std::fs::read(&b_copy).expect("kept"), b"changed in the bin");
    assert!(!left_bin(&conn, &b_row));
    assert_eq!(
        report
            .kept_copies
            .iter()
            .map(|kept| (kept.path.clone(), kept.why))
            .collect::<Vec<_>>(),
        [(b_copy, KeptWhy::Changed)]
    );
    for (copy, row) in [(&c_copy, &c_row), (&c_cover, &c_cover_row)] {
        assert!(copy.is_file(), "a copy a put-back uses stays");
        assert!(!left_bin(&conn, row));
    }
    assert_eq!(report.waited, 2);
    assert!(d_copy.is_file(), "a removal made after the count stays");
    assert!(!left_bin(&conn, &d_row));
}

/// The hourly expiry and an Empty run by the jobs module at once: between
/// them every copy is deleted or found gone exactly once and every row is
/// marked, and the Empty's record says what it took. An Empty that gave up
/// shows as stopped until the hourly expiry empties the bin.
#[tokio::test]
async fn expiry_and_an_empty_at_once_mark_every_copy() {
    use droppedneedle_kernel::jobs::queue::{Handlers, JobQueue, start_runners};
    use droppedneedle_library::removal::Mutations;
    use droppedneedle_library::removal::recycle_bin::{self, EmptyingState};

    let (scratch, library, music) = bare_library("lib-empty-and-expiry").await;
    for folder in ["A", "B", "C", "D"] {
        plant(&music, &format!("{folder}/01.flac"), "flac_no_tags.flac");
    }
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let mutations = Mutations::new(&library);
    let remove = |folder: &str| -> String {
        let track = library
            .scan_store
            .track_at("music", &format!("{folder}/01.flac"))
            .unwrap()
            .expect("track indexed");
        let album: String = conn
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("album");
        mutations
            .remove_album(&album, true, true, "admin")
            .expect("album removed");
        track
    };
    let age = |track: &str| {
        conn.execute(
            "UPDATE library_publish_replacements SET recycled_at = recycled_at - 40 * 86400000 \
             WHERE replaced_track_id = ?1",
            [track],
        )
        .expect("copy ages past the retention");
    };
    let copies: Vec<(PathBuf, String)> = ["A", "B", "C"]
        .map(|folder| copy_of(&conn, &remove(folder)))
        .into_iter()
        .collect();
    conn.execute(
        "UPDATE library_publish_replacements SET recycled_at = recycled_at - 40 * 86400000",
        [],
    )
    .expect("copies age past the retention");
    std::fs::remove_file(&copies[1].0).expect("one copy is deleted by hand");
    let publishing = &library.publishing;
    recycle_bin::request_empty(publishing, library.clock.now_ms(), "admin").expect("queued");
    let supervisor = droppedneedle_kernel::jobs::Supervisor::new(
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        droppedneedle_kernel::jobs::CancellationToken::new(),
    );
    start_runners(
        &JobQueue::new(library.db.clone(), library.clock.clone()),
        &supervisor,
        Handlers::default().with(recycle_bin::SPEC, recycle_bin::handler(publishing)),
    )
    .expect("runner starts");
    let hourly = publishing.clone();
    let report = tokio::task::spawn_blocking(move || hourly.recycle_expiry_tick(&|| true))
        .await
        .expect("expiry thread")
        .expect("expiry runs");
    // The runner's work runs on blocking threads and commits its completion to
    // SQLite, so wake on `db.commits()` instead of sleeping in a poll loop.
    let mut commits = library.db.commits();
    tokio::time::timeout(crate::common::PATIENCE, async {
        loop {
            commits.borrow_and_update();
            if recycle_bin::state(publishing).await.expect("state") == EmptyingState::Idle {
                return;
            }
            commits.changed().await.expect("database stays open");
        }
    })
    .await
    .expect("the empty finishes");

    for (copy, row) in &copies {
        assert!(!copy.exists());
        assert!(left_bin(&conn, row), "{row} is marked");
    }
    let emptied = recycle_bin::last_emptied(publishing)
        .expect("read")
        .expect("the empty recorded what it did");
    assert_eq!(emptied.by.as_deref(), Some("Admin"));
    assert_eq!(
        emptied.deleted as usize + report.deleted + report.gone,
        copies.len(),
        "each copy is counted once"
    );

    let runner = droppedneedle_kernel::jobs::queue::runner::runner_name(recycle_bin::EMPTY);
    supervisor.cancel(&runner, crate::common::PATIENCE).await;
    assert!(!supervisor.is_running(&runner), "the runner stops");
    let d = remove("D");
    recycle_bin::request_empty(publishing, library.clock.now_ms(), "admin").expect("queued");
    conn.execute(
        "UPDATE durable_jobs SET state = 'failed', finished_at = 1, lease_owner = NULL, \
         lease_expires_at = NULL WHERE kind = 'library.recycle_bin_empty' AND state <> 'done'",
        [],
    )
    .expect("the empty gives up");
    assert_eq!(
        recycle_bin::state(publishing).await.expect("state"),
        EmptyingState::Stopped
    );
    age(&d);
    let hourly = publishing.clone();
    tokio::task::spawn_blocking(move || hourly.recycle_expiry_tick(&|| true))
        .await
        .expect("expiry thread")
        .expect("expiry runs");
    assert!(left_bin(&conn, &copy_of(&conn, &d).1));
    assert_eq!(
        recycle_bin::state(publishing).await.expect("state"),
        EmptyingState::Idle,
        "a stopped empty clears once the bin is empty"
    );
}

/// A removed album leaves the album list and its artist's page at once,
/// with both totals, while its link still opens it. Put back lists it
/// again.
#[tokio::test]
async fn a_removed_album_leaves_the_lists_until_it_is_put_back() {
    let rig = Rig::start("lib-removed-listed").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "One/LP/01.flac", "flac_full_01.flac");
    plant(&music, "Two/LP/01.flac", "flac_full_01.flac");
    app.add_library_folder("music", &music).await;
    let album_at = |path: &str| -> String {
        let track = rig
            .scan_store
            .track_at("music", path)
            .unwrap()
            .expect("track indexed");
        app.db()
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("album id")
    };
    let (removed, kept) = (album_at("One/LP/01.flac"), album_at("Two/LP/01.flac"));
    let get = |uri: String| {
        let headers = &headers;
        async move {
            let (status, body) = app.call("GET", &uri, headers, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            body
        }
    };
    let album = get(format!("/api/v3/library/albums/{removed}")).await;
    let artist = album["artist_id"].as_str().expect("artist id").to_owned();
    let lists = || {
        let artist = artist.clone();
        async move {
            let mut listed = Vec::new();
            for uri in [
                "/api/v3/library/albums?limit=50".to_owned(),
                format!("/api/v3/library/artists/{artist}/albums?limit=50"),
            ] {
                let page = get(uri).await;
                let mut ids: Vec<(String, u64)> = page["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .map(|item| {
                        let id = item["id"].as_str().expect("id").to_owned();
                        (id, item["track_count"].as_u64().expect("count"))
                    })
                    .collect();
                ids.sort();
                assert_eq!(page["total"], json!(ids.len()), "{page}");
                listed.push(ids);
            }
            listed
        }
    };

    let mut both = vec![(removed.clone(), 1), (kept.clone(), 1)];
    both.sort();
    assert_eq!(lists().await, [both.clone(), both.clone()], "before");

    let uri = format!(
        "/api/v3/library/albums/{removed}?expected_revision={}&expected_listing_revision={}&delete_files=true",
        album["row_revision"], album["listing_revision"]
    );
    let (status, body) = app.call("DELETE", &uri, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let only = vec![(kept.clone(), 1)];
    assert_eq!(lists().await, [only.clone(), only], "in the bin: gone");
    let opened = get(format!("/api/v3/library/albums/{removed}")).await;
    assert_eq!(opened["id"], json!(removed), "its link still opens it");
    assert_eq!(opened["track_count"], json!(0));

    let removals = get(format!("/api/v3/library/albums/{removed}/removals")).await;
    let removal = removals["items"][0]["id"]
        .as_str()
        .expect("removal id")
        .to_owned();
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{removed}/removals/{removal}/put-back"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(lists().await, [both.clone(), both], "put back: listed");
    rig.stop().await;
}

/// An album whose files are gone leaves the lists and its copy's Copies,
/// opens by id, and is listed again when its files return.
#[tokio::test]
async fn an_album_without_files_leaves_the_lists() {
    let rig = Rig::start("lib-file-less-unlisted").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "a/01.flac", "flac_full_01.flac");
    plant(&music, "b/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    app.scan_library().await;
    let store = &rig.scan_store;
    let a1 = store.track_at("music", "a/01.flac").unwrap().expect("a/01");
    let b1 = store.track_at("music", "b/01.flac").unwrap().expect("b/01");
    let gone = store.album_for_track(&a1).unwrap().expect("album a");
    let kept = store.album_for_track(&b1).unwrap().expect("album b");
    for album in [&gone, &kept] {
        app.seed_with(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', 'rg-shared', 'manual', 1)",
            [album],
        )
        .await;
    }
    let get = |uri: String| {
        let headers = &headers;
        async move {
            let (status, body) = app.call("GET", &uri, headers, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            body
        }
    };
    let ids = |page: &Value| -> Vec<String> {
        let mut ids: Vec<String> = page["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_owned())
            .collect();
        ids.sort();
        ids
    };
    let artist = get(format!("/api/v3/library/albums/{kept}")).await["artist_id"]
        .as_str()
        .expect("artist id")
        .to_owned();
    let lists = || async {
        let mut listed = Vec::new();
        for uri in [
            "/api/v3/library/albums?limit=50".to_owned(),
            format!("/api/v3/library/artists/{artist}/albums?limit=50"),
        ] {
            let page = get(uri).await;
            assert_eq!(page["total"], json!(ids(&page).len()), "{page}");
            listed.push(ids(&page));
        }
        listed
    };
    let copies = |album: &str| {
        let uri = format!("/api/v3/library/albums/{album}/copies");
        async move { ids(&get(uri).await) }
    };

    std::fs::remove_dir_all(music.join("a")).expect("the folder is deleted");
    app.scan_library().await;
    let only = vec![kept.clone()];
    assert_eq!(lists().await, [only.clone(), only], "gone from the lists");
    assert!(
        copies(&kept).await.is_empty(),
        "gone from its copy's Copies"
    );
    assert_eq!(
        copies(&gone).await,
        std::slice::from_ref(&kept),
        "its own Copies"
    );
    let opened = get(format!("/api/v3/library/albums/{gone}")).await;
    assert_eq!(opened["id"], json!(gone), "its link still opens it");
    assert_eq!(opened["track_count"], json!(0), "{opened}");

    plant(&music, "a/01.flac", "flac_full_01.flac");
    app.scan_library().await;
    let mut both = vec![gone.clone(), kept.clone()];
    both.sort();
    assert_eq!(lists().await, [both.clone(), both], "its files are back");
    rig.stop().await;
}

/// A heart and rating on a copy whose files are gone follow to the copy
/// with files; that copy keeps its own rating; plays stay; a local-only
/// album keeps its heart; the copy's history shows the move. A copy whose
/// files Put back can still bring home keeps its heart. The marks wait a
/// day after the files went missing, so a share that was briefly not
/// mounted moves nothing.
#[tokio::test]
async fn marks_on_a_copy_without_files_follow_to_the_copy_with_files() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::http::history::album_history_view;
    use droppedneedle_library::removal::Mutations;

    let clock = Arc::new(ManualClock::at(
        droppedneedle_kernel::clock::SystemClock.now_ms(),
    ));
    let (scratch, library, music) =
        bare_library_at("lib-marks-follow-copy", None, clock.clone()).await;
    for folder in ["gone", "kept", "local", "binned"] {
        plant(&music, &format!("{folder}/01.flac"), "flac_full_01.flac");
    }
    add_music_root(&library, &music).await;
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let read = |sql: &str| -> Vec<String> {
        let mut stmt = db.prepare(sql).expect("query prepares");
        stmt.query_map([], |row| row.get(0))
            .expect("query runs")
            .collect::<Result<_, _>>()
            .expect("rows read")
    };
    let album_of = |folder: &str| -> String {
        db.query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = ?1",
            [format!("{folder}/01.flac")],
            |row| row.get(0),
        )
        .expect("album found")
    };
    let (gone, kept, local) = (album_of("gone"), album_of("kept"), album_of("local"));
    let binned = album_of("binned");
    db.execute_batch(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('{gone}', 'musicbrainz', 'rg-shared', 'rel-gone', 'automatic', 1), \
         ('{kept}', 'musicbrainz', 'rg-shared', 'rel-kept', 'automatic', 1), \
         ('{binned}', 'musicbrainz', 'rg-shared', 'rel-binned', 'automatic', 1); \
         INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('fan', 'Fan', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('fan', 'album', '{gone}', 7), ('fan', 'album', '{local}', 7), \
         ('fan', 'album', '{binned}', 7); \
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES \
         ('fan', 'album', '{gone}', 4, 7), ('fan', 'album', '{kept}', 2, 8); \
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) SELECT 'played', 'fan', id, local_album_id, \
         'Song', 'Artist', 7 FROM local_tracks WHERE local_album_id = '{gone}'; \
         INSERT INTO library_management_overrides (id, subject_kind, local_album_id, \
         field_name, value_json, mode, actor_user_id, reason, subject_revision, created_at, \
         updated_at) VALUES ('edit', 'album', '{kept}', 'title', '\"Kept\"', 'replace', \
         'fan', 'tag_editor', 1, 7, 7);"
    ))
    .expect("marks and a tag edit planted");
    add_admin(&library);
    Mutations::new(&library)
        .remove_album(&binned, true, true, "admin")
        .expect("the binned copy is removed");

    std::fs::remove_dir_all(music.join("gone")).expect("the copy's folder is deleted");
    std::fs::remove_dir_all(music.join("local")).expect("the local album's folder is deleted");
    rescan(&library).await;
    let worker = crate::common::library::repair_worker(&library);
    let settle = || async {
        for _ in 0..20 {
            if !droppedneedle_library::repairs::tick(&worker, "worker").await {
                break;
            }
        }
    };
    clock.advance(3_600_000);
    settle().await;
    let mut waiting = vec![gone.clone(), local.clone(), binned.clone()];
    waiting.sort();
    assert_eq!(
        read("SELECT item_id FROM catalog_user_favorites ORDER BY item_id"),
        waiting,
        "an hour after the files went missing the heart stays"
    );

    clock.advance(86_400_000);
    rescan(&library).await;
    settle().await;

    let mut hearts = vec![kept.clone(), local.clone(), binned.clone()];
    hearts.sort();
    assert_eq!(
        read("SELECT item_id FROM catalog_user_favorites ORDER BY item_id"),
        hearts,
        "the heart followed to the copy with files; the local album and the \
         copy in the recycle bin kept their own"
    );
    assert_eq!(
        read("SELECT item_id || ' ' || rating FROM catalog_user_ratings"),
        [format!("{kept} 2")],
        "the copy keeps its own rating"
    );
    assert_eq!(
        read(
            "SELECT json_extract(before_json, '$.superseded_ratings[0].rating') \
             || ' ' || json_extract(before_json, '$.from_album_id') \
             FROM library_catalog_actions WHERE reason_code = 'MARKS_FOLLOWED_TO_COPY'"
        ),
        [format!("4 {gone}")],
        "the dropped rating is kept in the audit"
    );
    assert!(
        read(&format!("SELECT id FROM local_albums WHERE id = '{gone}'")).is_empty(),
        "the empty duplicate copy is pruned"
    );
    assert_eq!(
        read(
            "SELECT COALESCE(local_album_id, '<unlinked>') || ' ' || track_name \
             FROM library_play_history"
        ),
        ["<unlinked> Song"],
        "plays stay unlinked after the empty duplicate is pruned"
    );
    let ops = crate::common::library::operations(&library);
    let view = album_history_view(&ops, &kept, "fan").expect("history reads");
    let items = serde_json::to_value(view).expect("history serializes")["items"].clone();
    assert!(
        items
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["kind"] == "marks_followed"),
        "{items}"
    );
}

/// The bin page lists a removal with its files and their size, offers
/// Put back, and lists it no more once its files are back.
#[tokio::test]
async fn the_bin_lists_a_removal_until_it_is_put_back() {
    use droppedneedle_library::publish::bin_contents::{self, BinKind};
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-bin-page").await;
    plant(&music, "Back/01.flac", "flac_no_tags.flac");
    plant(&music, "Back/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let size: u64 = ["Back/01.flac", "Back/02.flac"]
        .iter()
        .map(|rel| std::fs::metadata(music.join(rel)).expect("file").len())
        .sum();
    let track = library
        .scan_store
        .track_at("music", "Back/01.flac")
        .unwrap()
        .expect("track indexed");
    let album: String = conn
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("album");
    let mutations = Mutations::new(&library);
    let removal = mutations
        .remove_album(&album, true, true, "admin")
        .expect("album removed")
        .removal_id
        .expect("removal id");
    let sandbox = library.publishing.expiry_sandbox();

    let page = bin_contents::page(&library.db, sandbox.as_ref(), None, 50).expect("bin read");
    assert_eq!(page.items.len(), 1, "{page:?}");
    let listed = &page.items[0];
    assert_eq!(
        (
            listed.id.as_str(),
            listed.kind,
            listed.files,
            listed.bytes,
            listed.can_put_back
        ),
        (removal.as_str(), BinKind::Album, 2, size, true)
    );
    assert_eq!(
        listed.album.as_ref().map(|album| album.id.as_str()),
        Some(album.as_str())
    );

    mutations
        .put_back(&album, &removal, "admin")
        .expect("album put back");
    let page = bin_contents::page(&library.db, sandbox.as_ref(), None, 50).expect("bin read");
    assert!(
        page.items.is_empty(),
        "a removal put back has left the bin: {page:?}"
    );
}

/// A put-back stopped at any step ends, once recovery has run, with
/// every file either back home with its track listed and the undo spent,
/// or still in the recycle bin with its track missing and the undo there
/// to use: never a file at home without its track, never one in neither
/// place. Only a put-back that committed answers that it put files back.
/// It holds both when the bin is on the album's disk, where each file
/// comes home as a hard link of its copy in the bin, and when it is not,
/// where each file is copied.
#[tokio::test]
async fn a_put_back_stopped_at_any_step_ends_in_the_bin_or_home() {
    use droppedneedle_library::publish::CrashPoint;
    use droppedneedle_library::publish::place::Seams;
    use droppedneedle_library::removal::Mutations;
    use std::os::unix::fs::MetadataExt as _;

    let (scratch, library, music) = bare_library("lib-put-back-stopped").await;
    let mut points = CrashPoint::all();
    points.push(CrashPoint::AfterFirstFileStaged);
    points.push(CrashPoint::AfterTempWritten);
    let cases: Vec<(CrashPoint, bool)> = points
        .into_iter()
        .flat_map(|point| [(point, false), (point, true)])
        .collect();
    for index in 0..cases.len() {
        plant(&music, &format!("Case{index}/01.flac"), "flac_no_tags.flac");
        plant(&music, &format!("Case{index}/02.flac"), "flac_no_tags.flac");
    }
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let bin = music.join(".recycle");

    for (index, (point, copied)) in cases.into_iter().enumerate() {
        let case = format!("case {index} ({point:?}, copied {copied})");
        let (album, tracks, paths, action) =
            removed_extras(&library, &music, &conn, &format!("Case{index}"));
        let binned = walk_files(&bin).len();

        library.publishing.set_publish_seams(Seams {
            copy_put_back: copied,
            ..Seams::default()
        });
        library.publishing.arm_publish_crash(Some(point));
        let answer = Mutations::new(&library).put_back(&album, &action, "admin");
        library.publishing.arm_publish_crash(None);
        library.publishing.set_publish_seams(Seams::default());
        if matches!(
            point,
            CrashPoint::AfterStage
                | CrashPoint::AfterFirstFileStaged
                | CrashPoint::AfterTempWritten
        ) {
            let temps: Vec<PathBuf> = walk_files(&music.join(format!("Case{index}")))
                .into_iter()
                .filter(|path| {
                    path.file_name().is_some_and(|name| {
                        name.to_string_lossy()
                            .starts_with(".droppedneedle-management-")
                    })
                })
                .collect();
            assert!(!temps.is_empty(), "{case}: a temp waits beside home");
            for temp in &temps {
                let links = std::fs::metadata(temp).expect("temp stats").nlink();
                assert_eq!(
                    links,
                    if copied { 1 } else { 2 },
                    "{case}: {} is a link of its copy in the bin only on one disk",
                    temp.display()
                );
            }
        }
        let committed = matches!(
            point,
            CrashPoint::AfterCatalogCommit | CrashPoint::DuringCleanup
        );
        assert_eq!(
            answer.is_ok(),
            committed,
            "{case}: only a put-back that committed answers that it put files back: {answer:?}"
        );
        library.publishing.publish_tick().expect("recovery runs");

        let home: Vec<bool> = paths.iter().map(|path| path.exists()).collect();
        assert!(
            home.iter().all(|at| *at == home[0]),
            "{case}: the files end together: {home:?}"
        );
        for (path, track) in paths.iter().zip(&tracks) {
            let listed = availability_of(&conn, track) == "indexed";
            assert_eq!(
                path.exists(),
                listed,
                "{case}: {} and its track",
                path.display()
            );
        }
        let back = home[0];
        let unwinds = matches!(
            point,
            CrashPoint::AfterFirstFileStaged | CrashPoint::AfterTempWritten
        );
        assert_eq!(
            back, !unwinds,
            "{case}: staged in full resumes, else unwinds"
        );
        assert_eq!(
            walk_files(&bin).len(),
            if back { binned - 2 } else { binned },
            "{case}: a copy leaves the bin exactly when its file is home"
        );
        assert_eq!(
            restored_actions(&conn, &album),
            i64::from(back),
            "{case}: the undo"
        );
        assert!(
            no_hidden_files(&music.join(format!("Case{index}"))),
            "{case}: no hidden copy is left"
        );
    }
}

/// Nothing to move still settles the rows: recycling tracks whose files
/// are all gone already moves no file but takes the tracks out of the
/// library, and putting back files all moved home by hand moves no file
/// but lists their tracks again and spends the undo.
#[tokio::test]
async fn nothing_to_move_still_settles_the_rows() {
    use droppedneedle_library::removal::Mutations;

    let case = "files already gone";
    let (scratch, library, music) = bare_library("lib-recycle-all-gone").await;
    plant(&music, "Gone/01.flac", "flac_no_tags.flac");
    plant(&music, "Gone/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let tracks: Vec<String> = ["01.flac", "02.flac"]
        .iter()
        .map(|name| {
            library
                .scan_store
                .track_at("music", &format!("Gone/{name}"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album: String = conn
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&tracks[0]],
            |row| row.get(0),
        )
        .expect("album id");
    for name in ["01.flac", "02.flac"] {
        std::fs::remove_file(music.join(format!("Gone/{name}"))).expect("file goes");
    }

    Mutations::new(&library)
        .recycle_album_files(&album, &tracks, "admin")
        .expect("the tracks are taken out");
    for track in &tracks {
        assert_eq!(availability_of(&conn, track), "missing", "{case}");
    }

    let case = "files already home";
    let (scratch, library, music) = bare_library("lib-put-back-all-home").await;
    plant(&music, "Home/01.flac", "flac_no_tags.flac");
    plant(&music, "Home/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, tracks, paths, action) = removed_extras(&library, &music, &conn, "Home");
    for path in &paths {
        let name = path.file_name().expect("name");
        let copy = walk_files(&music.join(".recycle"))
            .into_iter()
            .find(|copy| copy.file_name() == Some(name))
            .expect("its copy");
        // The removal took the folder it emptied.
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folder made");
        std::fs::rename(&copy, path).expect("moved home by hand");
    }

    Mutations::new(&library)
        .put_back(&album, &action, "admin")
        .expect("the files are listed again");
    for track in &tracks {
        assert_eq!(availability_of(&conn, track), "indexed", "{case}");
    }
    assert_eq!(
        restored_actions(&conn, &album),
        1,
        "{case}: the undo is spent"
    );
}

/// A removed file whose copy in the recycle bin cannot be used stays out
/// and is named; the rest come back. A copy gone from the bin: each file
/// back keeps its permission bits and modified time and its track is listed
/// at once, the audit names the missing one, and when no copy is left
/// nothing is put back and the undo stays. A copy changed in the bin in a
/// way that keeps its size and modified time stays there.
#[tokio::test]
async fn put_back_names_a_copy_it_cannot_use() {
    use droppedneedle_library::removal::{MutationError, Mutations};
    use std::os::unix::fs::PermissionsExt as _;

    let case = "copy gone from the bin";
    let (scratch, library, music) = bare_library("lib-put-back-gone").await;
    for name in ["01.flac", "02.flac"] {
        let path = plant(&music, &format!("Gone/{name}"), "flac_no_tags.flac");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("mode set");
    }
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let modified = std::fs::metadata(music.join("Gone/01.flac"))
        .and_then(|meta| meta.modified())
        .expect("modified time");
    let (album, tracks, paths, action) = removed_extras(&library, &music, &conn, "Gone");
    let copy_of_02 = walk_files(&music.join(".recycle"))
        .into_iter()
        .find(|path| path.ends_with("02.flac"))
        .expect("02's copy");
    std::fs::remove_file(&copy_of_02).expect("copy goes");

    let missing = Mutations::new(&library)
        .put_back(&album, &action, "admin")
        .expect("the rest come back");
    assert_eq!(missing, ["Gone/02.flac"], "{case}");
    assert!(paths[0].exists() && !paths[1].exists(), "{case}");
    assert_eq!(
        std::fs::metadata(&paths[0])
            .expect("home")
            .permissions()
            .mode()
            & 0o777,
        0o640,
        "{case}: the file keeps its permission bits"
    );
    assert_eq!(
        std::fs::metadata(&paths[0])
            .and_then(|meta| meta.modified())
            .expect("modified time"),
        modified,
        "{case}: and its modified time"
    );
    assert_eq!(
        library
            .scan_store
            .track_at("music", "Gone/01.flac")
            .unwrap()
            .as_deref(),
        Some(tracks[0].as_str()),
        "{case}: listed at once, under its own id"
    );
    assert_eq!(availability_of(&conn, &tracks[1]), "missing", "{case}");
    let after: String = conn
        .query_row(
            "SELECT after_json FROM library_catalog_actions \
             WHERE action_kind = 'files_put_back' AND local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("audit row");
    assert!(after.contains("Gone/02.flac"), "{case}: {after}");

    let again = Mutations::new(&library)
        .recycle_album_files(&album, std::slice::from_ref(&tracks[0]), "admin")
        .expect("removed again")
        .removal_id
        .expect("removal id");
    for copy in walk_files(&music.join(".recycle")) {
        std::fs::remove_file(copy).expect("copy goes");
    }
    for _ in 0..2 {
        let refused = Mutations::new(&library).put_back(&album, &again, "admin");
        assert!(
            matches!(
                &refused,
                Err(MutationError::Conflict(reason)) if reason.code == "RECYCLED_FILES_GONE"
            ),
            "{case}: no copy left: {refused:?}"
        );
    }

    let case = "copy changed in the bin";
    let (scratch, library, music) = bare_library("lib-put-back-edited").await;
    plant(&music, "Edited/01.flac", "flac_no_tags.flac");
    plant(&music, "Edited/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, tracks, paths, action) = removed_extras(&library, &music, &conn, "Edited");
    let copy = walk_files(&music.join(".recycle"))
        .into_iter()
        .find(|path| path.ends_with("02.flac"))
        .expect("02's copy");
    let modified = std::fs::metadata(&copy)
        .and_then(|meta| meta.modified())
        .expect("modified time");
    let mut bytes = std::fs::read(&copy).expect("copy reads");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&copy)
        .expect("copy opens");
    std::os::unix::fs::FileExt::write_all_at(&file, &bytes[last..], last as u64)
        .expect("copy edited in place");
    file.set_modified(modified).expect("modified time kept");
    drop(file);
    // The edit came a clock tick after the copy landed: the kernel's
    // change time is coarse, and this test is quicker than one tick.
    let stamped = conn
        .execute(
            "UPDATE library_publish_replacements SET binned_stat_json = \
             json_set(binned_stat_json, '$.ctime_ns', \
             json_extract(binned_stat_json, '$.ctime_ns') - 1) \
             WHERE binned_stat_json IS NOT NULL AND recycle_to = ?1",
            [copy.to_string_lossy()],
        )
        .expect("landing stamped a tick earlier");
    assert_eq!(stamped, 1, "{case}");

    let missing = Mutations::new(&library)
        .put_back(&album, &action, "admin")
        .expect("the rest come back");
    assert_eq!(missing, ["Edited/02.flac"], "{case}");
    assert!(paths[0].exists() && !paths[1].exists(), "{case}");
    assert_eq!(availability_of(&conn, &tracks[0]), "indexed", "{case}");
    assert_eq!(availability_of(&conn, &tracks[1]), "missing", "{case}");
    assert!(copy.exists(), "{case}: the changed copy stays in the bin");
}

/// A removed file still waiting under its hidden name for a recycle bin
/// that cannot take it yet is put back from there, and the undo is spent
/// only by a put-back that happened. Once the bin works again, nothing
/// reaches it, and the removal's own row settles.
#[tokio::test]
async fn put_back_takes_a_file_still_waiting_for_the_bin() {
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-put-back-waiting").await;
    plant(&music, "Wait/01.flac", "flac_no_tags.flac");
    plant(&music, "Wait/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    // Something takes the bin folder's name once the removal's checks
    // passed: no file can move in.
    let blocker = music.join(".recycle");
    let planted = blocker.clone();
    library.publishing.set_publish_hooks(
        None,
        Some(Box::new(move |_| {
            if !planted.exists() {
                std::fs::write(&planted, b"in the way").expect("bin blocked");
            }
        })),
    );
    let conn = scratch_db(&scratch);
    let (album, tracks, paths, action) = removed_extras(&library, &music, &conn, "Wait");
    library.publishing.set_publish_hooks(None, None);
    assert!(paths.iter().all(|path| !path.exists()));
    assert!(
        !no_hidden_files(&music.join("Wait")),
        "the files wait hidden"
    );

    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(answer.is_ok(), "{answer:?}");
    for (path, track) in paths.iter().zip(&tracks) {
        assert!(path.exists(), "{} is home", path.display());
        assert_eq!(availability_of(&conn, track), "indexed");
    }
    assert_eq!(restored_actions(&conn, &album), 1);
    assert!(
        no_hidden_files(&music.join("Wait")),
        "no hidden copy is left"
    );

    std::fs::remove_file(&blocker).expect("bin unblocked");
    library.publishing.publish_tick().expect("recovery runs");
    assert!(
        walk_files(&music.join(".recycle")).is_empty(),
        "nothing reached the bin"
    );
    let unsettled: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_publish_journal \
             WHERE kind = 'remove' AND state <> 'cleaned'",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(unsettled, 0, "the removal's rows settled");
    assert!(paths.iter().all(|path| path.exists()));
}

/// A removed track whose row gave its path up to a hidden name (another
/// file stood there for a while) is put back. With no other track there,
/// or another track now missing there (which gives the path up in turn),
/// it gets its path back with its file: same id, listed at its old place.
/// With its file put back by hand while another track is listed at the
/// path, it stays as it is: the other file still comes back, once, and a
/// second press finds nothing to do rather than refusing on every try.
#[tokio::test]
async fn put_back_when_a_track_gave_its_path_up() {
    use droppedneedle_library::removal::{MutationError, Mutations};

    let case = "no other track";
    let (scratch, library, music) = bare_library("lib-put-back-gone-row").await;
    plant(&music, "Moved/01.flac", "flac_no_tags.flac");
    plant(&music, "Moved/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, tracks, paths, action) = removed_extras(&library, &music, &conn, "Moved");
    // As a scan leaves it after other music stood at the path.
    let hidden = format!(".droppedneedle-management-gone/{}/Moved/01.flac", tracks[0]);
    conn.execute(
        "UPDATE local_tracks SET relative_path = ?2, path_hash = ?2 WHERE id = ?1",
        rusqlite::params![tracks[0], hidden],
    )
    .expect("row gives its path up");

    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(answer.is_ok(), "{case}: {answer:?}");
    assert!(paths.iter().all(|path| path.exists()), "{case}");
    for (name, track) in ["Moved/01.flac", "Moved/02.flac"].iter().zip(&tracks) {
        assert_eq!(
            library
                .scan_store
                .track_at("music", name)
                .unwrap()
                .as_deref(),
            Some(track.as_str()),
            "{case}: {name} is listed under its own id"
        );
    }

    let case = "another track missing there";
    let (scratch, library, music) = bare_library("lib-put-back-occupant").await;
    plant(&music, "Held/01.flac", "flac_no_tags.flac");
    plant(&music, "Held/02.flac", "flac_no_tags.flac");
    plant(&music, "OtherHeld/09.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let (album, tracks, paths, action, other) =
        removed_with_path_taken(&scratch, &library, &music, "Held", "missing");

    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(answer.is_ok(), "{case}: {answer:?}");
    assert!(paths.iter().all(|path| path.exists()), "{case}");
    for (name, track) in ["Held/01.flac", "Held/02.flac"].iter().zip(&tracks) {
        assert_eq!(
            library
                .scan_store
                .track_at("music", name)
                .unwrap()
                .as_deref(),
            Some(track.as_str()),
            "{case}: {name} is listed under its own id"
        );
    }
    let conn = scratch_db(&scratch);
    let (rel, availability): (String, String) = conn
        .query_row(
            "SELECT relative_path, availability FROM local_tracks WHERE id = ?1",
            [&other],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("other track");
    assert!(
        rel.starts_with(".droppedneedle-management-gone/"),
        "{case}: the other track gave the path up: {rel}"
    );
    assert_eq!(availability, "missing", "{case}");

    let case = "another track listed there";
    let (scratch, library, music) = bare_library("lib-put-back-home-other").await;
    plant(&music, "Twin/01.flac", "flac_no_tags.flac");
    plant(&music, "Twin/02.flac", "flac_no_tags.flac");
    plant(&music, "OtherTwin/09.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let (album, tracks, paths, action, other) =
        removed_with_path_taken(&scratch, &library, &music, "Twin", "indexed");
    let copy = walk_files(&music.join(".recycle"))
        .into_iter()
        .find(|copy| copy.ends_with("01.flac"))
        .expect("01's copy");
    // The removal took the emptied folder along; whoever moves the file
    // home makes it again.
    std::fs::create_dir_all(paths[0].parent().expect("folder")).expect("folder made");
    std::fs::rename(&copy, &paths[0]).expect("moved home by hand");

    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(answer.is_ok(), "{case}: {answer:?}");
    let conn = scratch_db(&scratch);
    assert_eq!(availability_of(&conn, &tracks[1]), "indexed", "{case}");
    assert_eq!(availability_of(&conn, &tracks[0]), "missing", "{case}");
    assert_eq!(
        library
            .scan_store
            .track_at("music", "Twin/01.flac")
            .unwrap()
            .as_deref(),
        Some(other.as_str()),
        "{case}: the other track keeps the path"
    );
    assert_eq!(restored_actions(&conn, &album), 1, "{case}");
    let again = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(
        matches!(&again, Err(MutationError::NotFound(reason)) if reason.code == "NOTHING_TO_RESTORE"),
        "{case}: {again:?}"
    );
}

/// A link made inside the library folder after a removal is never
/// followed home: the put-back is refused, nothing is written where the
/// link points, the copy stays in the bin, and the undo still works once
/// the link is gone.
#[tokio::test]
async fn put_back_never_follows_a_link_in_the_library() {
    use droppedneedle_library::removal::{MutationError, Mutations};

    let (scratch, library, music) = bare_library("lib-put-back-link").await;
    plant(&music, "Linked/LP/01.flac", "flac_no_tags.flac");
    plant(&music, "Linked/LP/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, _, paths, action) = removed_extras(&library, &music, &conn, "Linked/LP");
    let outside = scratch.to_path_buf().join("outside");
    std::fs::create_dir_all(&outside).expect("outside folder");
    let folder = music.join("Linked/LP");
    assert!(
        !music.join("Linked").exists(),
        "the removal took the folders it emptied"
    );
    std::fs::create_dir_all(music.join("Linked")).expect("artist folder made");
    std::os::unix::fs::symlink(&outside, &folder).expect("link made");

    let refused = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(
        matches!(
            &refused,
            Err(MutationError::Conflict(reason)) if reason.code == "FILE_OUTSIDE_ROOT"
        ),
        "{refused:?}"
    );
    assert!(
        walk_files(&outside).is_empty(),
        "nothing went through the link"
    );
    assert_eq!(
        walk_files(&music.join(".recycle")).len(),
        2,
        "the copies stay"
    );

    std::fs::remove_file(&folder).expect("link goes");
    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    assert!(answer.is_ok(), "{answer:?}");
    assert!(paths.iter().all(|path| path.exists()));
}

/// Two removed files of `folder`, with the first one's track moved to
/// the hidden name it gives its path up for and another track (planted
/// elsewhere, `availability` there) listed at that path instead. Answers
/// the album, the removed tracks, their paths, the undo's id and the
/// other track.
fn removed_with_path_taken(
    scratch: &Scratch,
    library: &LibrarySetup,
    music: &Path,
    folder: &str,
    availability: &str,
) -> (String, Vec<String>, Vec<PathBuf>, String, String) {
    let conn = scratch_db(scratch);
    let (album, tracks, paths, action) = removed_extras(library, music, &conn, folder);
    let other = library
        .scan_store
        .track_at("music", &format!("Other{folder}/09.flac"))
        .unwrap()
        .expect("other track indexed");
    let hidden = format!(
        ".droppedneedle-management-gone/{}/{folder}/01.flac",
        tracks[0]
    );
    conn.execute(
        "UPDATE local_tracks SET relative_path = ?2, path_hash = ?2 WHERE id = ?1",
        rusqlite::params![tracks[0], hidden],
    )
    .expect("row gives its path up");
    conn.execute(
        "UPDATE local_tracks SET relative_path = ?2, path_hash = ?2, availability = ?3 \
         WHERE id = ?1",
        rusqlite::params![other, format!("{folder}/01.flac"), availability],
    )
    .expect("another track takes the path");
    (album, tracks, paths, action, other)
}

/// Two files of `folder` removed while the bin could not take them, each
/// edited (size and modified time kept) while it waited under its hidden
/// name, then moved into the bin. Answers what [`removed_extras`] does
/// and the edited bytes.
fn removed_after_an_edit(
    library: &LibrarySetup,
    music: &Path,
    conn: &rusqlite::Connection,
    folder: &str,
) -> (String, Vec<String>, Vec<PathBuf>, String, Vec<Vec<u8>>) {
    let blocker = music.join(".recycle");
    let planted = blocker.clone();
    library.publishing.set_publish_hooks(
        None,
        Some(Box::new(move |_| {
            if !planted.exists() {
                std::fs::write(&planted, b"in the way").expect("bin blocked");
            }
        })),
    );
    let (album, tracks, paths, action) = removed_extras(library, music, conn, folder);
    library.publishing.set_publish_hooks(None, None);
    let mut edited = Vec::new();
    for hidden in walk_files(&music.join(folder)) {
        let modified = std::fs::metadata(&hidden)
            .and_then(|meta| meta.modified())
            .expect("modified time");
        let mut bytes = std::fs::read(&hidden).expect("hidden file reads");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&hidden)
            .expect("hidden file opens");
        std::os::unix::fs::FileExt::write_all_at(&file, &bytes[last..], last as u64)
            .expect("edited in place");
        file.set_modified(modified).expect("modified time kept");
        edited.push(bytes);
    }
    assert_eq!(edited.len(), 2, "both files wait hidden");
    std::fs::remove_file(&blocker).expect("bin unblocked");
    library.publishing.publish_tick().expect("recovery runs");
    assert_eq!(
        walk_files(&music.join(".recycle")).len(),
        2,
        "both in the bin"
    );
    (album, tracks, paths, action, edited)
}

/// Copies edited just before they reached the recycle bin are still exactly
/// the files that landed there: a put-back returns them as edited, and a
/// put-back that is refused leaves them as they landed, so emptying the
/// bin still deletes them.
#[tokio::test]
async fn put_back_of_copies_edited_before_the_bin() {
    use droppedneedle_library::removal::{MutationError, Mutations};

    let case = "put back";
    let (scratch, library, music) = bare_library("lib-put-back-edited-early").await;
    plant(&music, "Early/01.flac", "flac_no_tags.flac");
    plant(&music, "Early/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, tracks, paths, action, edited) =
        removed_after_an_edit(&library, &music, &conn, "Early");

    let missing = Mutations::new(&library)
        .put_back(&album, &action, "admin")
        .expect("put back");
    assert!(missing.is_empty(), "{case}: {missing:?}");
    for (path, track) in paths.iter().zip(&tracks) {
        let bytes = std::fs::read(path).expect("home");
        assert!(
            edited.contains(&bytes),
            "{case}: {} came back edited",
            path.display()
        );
        assert_eq!(availability_of(&conn, track), "indexed", "{case}");
    }
    assert!(
        walk_files(&music.join(".recycle")).is_empty(),
        "{case}: the copies left the bin"
    );

    let case = "put back refused";
    let (scratch, library, music) = bare_library("lib-put-back-edited-undone").await;
    plant(&music, "Undone/01.flac", "flac_no_tags.flac");
    plant(&music, "Undone/02.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let conn = scratch_db(&scratch);
    let (album, _, _, action, _) = removed_after_an_edit(&library, &music, &conn, "Undone");
    library.publishing.set_publish_hooks(
        Some(Box::new(|dest| {
            std::fs::write(dest, b"someone else's file").expect("planted");
        })),
        None,
    );
    let answer = Mutations::new(&library).put_back(&album, &action, "admin");
    library.publishing.set_publish_hooks(None, None);
    assert!(
        matches!(
            &answer,
            Err(MutationError::Conflict(reason)) if reason.code == "RESTORE_PATH_OCCUPIED"
        ),
        "{case}: {answer:?}"
    );
    assert_eq!(walk_files(&music.join(".recycle")).len(), 2, "{case}");

    conn.execute(
        "UPDATE library_publish_replacements SET recycled_at = recycled_at - 10000",
        [],
    )
    .expect("the copies reached the bin a little earlier");
    let before = library.clock.now_ms();
    let report = library
        .publishing
        .empty_recycle_bin(before, &|| true)
        .expect("the bin empties");
    assert_eq!(report.deleted, 2, "{case}: {report:?}");
    assert!(walk_files(&music.join(".recycle")).is_empty(), "{case}");
}

/// An admin closes a tag write that needs attention and never placed a
/// file: its row has no staged bytes to check.
#[tokio::test]
async fn an_admin_closes_a_write_that_placed_nothing() {
    use droppedneedle_library::management::recovery::Resolution;
    use droppedneedle_library::management::service::Management;

    let (scratch, library, music) = bare_library("lib-resolve-unstaged").await;
    plant(&music, "Stuck/01.flac", "flac_no_tags.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    scratch_db(&scratch)
        .execute_batch(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel, \
             staged, staged_sha256, state) VALUES ('stuck-000', 'stuck', 'audio', 'music', \
             'Stuck/01.flac', '.droppedneedle-management-stuck', '', 'needs_attention')",
        )
        .expect("journal row");

    let resolution = Management::new(&library)
        .resolve_bundle("stuck", "admin", false)
        .expect("closed");
    let Resolution::Closed(resolved) = resolution else {
        panic!("a write with no staged bytes closes");
    };
    assert_eq!(resolved.verified_files, 1);
}

/// An admin closes a write whose files are back as they were or gone:
/// closing checks each destination, records what it found, writes no file
/// and has a scan look at the folder. A file matching DroppedNeedle's
/// record of its bytes closes on its own; unknown bytes ask once.
#[tokio::test]
async fn an_admin_closes_a_write_put_back_by_hand_and_writes_nothing() {
    use droppedneedle_library::management::recovery::Resolution;
    use droppedneedle_library::management::service::Management;

    let (scratch, library, music) = bare_library("lib-resolve-put-back").await;
    let original = plant(&music, "Stuck/01.flac", "flac_no_tags.flac");
    let later = plant(&music, "Later/01.flac", "flac_full_02.flac");
    plant(&music, "Other/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    add_admin(&library);
    let before = droppedneedle_library::publish::paths::hash_regular_file(&original)
        .expect("hashed")
        .sha256;
    let later_hash = droppedneedle_library::publish::paths::hash_regular_file(&later)
        .expect("hashed")
        .sha256;
    let row = |bundle: &str, seq: u32, rel: &str, source_sha: &str| {
        format!(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, source_root, source_rel, \
             dest_root, dest_rel, staged, source_sha256, staged_sha256, state) VALUES \
             ('{bundle}-{seq:03}', '{bundle}', 'audio', 'music', '{rel}', 'music', '{rel}', \
             '.droppedneedle-management-{bundle}', '{source_sha}', 'written', 'needs_attention');"
        )
    };
    let db = scratch_db(&scratch);
    let recorded: Option<String> = db
        .query_row(
            "SELECT s.written_sha256 FROM local_tracks t \
             LEFT JOIN library_track_management_state s ON s.local_track_id = t.id \
             WHERE t.relative_path = 'Other/01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("other track row");
    assert_eq!(recorded, None, "the unknown file has no written record");
    db.execute(
        "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
         SELECT id, ?1 FROM local_tracks WHERE relative_path = 'Later/01.flac'",
        [&later_hash],
    )
    .expect("later record");
    db.execute_batch(&format!(
        "{}{}{}{}{}{}",
        row("back", 0, "Stuck/01.flac", &before),
        row("gone", 0, "Deleted/01.flac", &before),
        row("other", 0, "Other/01.flac", &before),
        row("later", 0, "Later/01.flac", &before),
        row("mixed", 0, "Later/01.flac", &before),
        row("mixed", 1, "Other/01.flac", &before),
    ))
    .expect("journal rows");
    plant(&music, "Replaced/01.flac", "flac_no_tags.flac");
    db.execute_batch(&format!(
        "{} INSERT INTO library_publish_replacements (journal_id, replaced_rel, \
         replaced_sha256, recycle_to) VALUES ('replaced-000', 'Replaced/01.flac', '{before}', \
         '.recycle/x');",
        row("replaced", 0, "Replaced/01.flac", "another-source"),
    ))
    .expect("a write that replaced a file");
    let files = || {
        walk_files(&music)
            .into_iter()
            .map(|path| {
                let bytes = std::fs::read(&path).expect("read");
                (path, bytes)
            })
            .collect::<Vec<_>>()
    };
    let on_disk = files();
    library.dirty.clear(&library.dirty.list());
    let management = Management::new(&library);
    let found = |bundle: &str| -> (i64, i64) {
        db.query_row(
            "SELECT as_before_files, empty_files FROM library_publish_resolutions \
             WHERE bundle_id = ?1",
            [bundle],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("resolution")
    };

    let changed = management
        .resolve_bundle("other", "admin", false)
        .expect("asks first");
    let Resolution::Changed(paths) = changed else {
        panic!("unknown bytes ask first");
    };
    assert_eq!(paths, vec!["Other/01.flac".to_owned()]);
    let resolutions: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_publish_resolutions WHERE bundle_id = 'other'",
            [],
            |row| row.get(0),
        )
        .expect("resolution count");
    assert_eq!(resolutions, 0, "asking records no resolution");
    assert!(library.dirty.is_empty(), "a close that asks starts no scan");
    assert_eq!(files(), on_disk, "asking writes no file");

    let kept = management
        .resolve_bundle("other", "admin", true)
        .expect("kept");
    let Resolution::Closed(kept) = kept else {
        panic!("keeping the current files closes the write");
    };
    assert_eq!(kept.verified_files, 1);
    assert_eq!(found("other"), (0, 0));
    assert_eq!(files(), on_disk, "keeping writes no file");
    library.dirty.clear(&library.dirty.list());

    let back = management
        .resolve_bundle("back", "admin", false)
        .expect("closed");
    let Resolution::Closed(back) = back else {
        panic!("a write put back as before closes");
    };
    assert_eq!(back.verified_files, 1);
    assert_eq!(library.dirty.list(), vec!["music".to_owned()]);
    let gone = management
        .resolve_bundle("gone", "admin", false)
        .expect("closed");
    let Resolution::Closed(gone) = gone else {
        panic!("a write whose file is gone closes");
    };
    assert_eq!(gone.verified_files, 1);
    assert_eq!(files(), on_disk, "closing writes no file");

    let later_closed = management
        .resolve_bundle("later", "admin", false)
        .expect("closed");
    let Resolution::Closed(later_closed) = later_closed else {
        panic!("a file matching DroppedNeedle's record closes without asking");
    };
    assert_eq!(later_closed.verified_files, 1);
    assert_eq!(found("later"), (0, 0));

    assert_eq!(found("back"), (1, 0));
    assert_eq!(found("gone"), (0, 1));
    management
        .resolve_bundle("replaced", "admin", false)
        .expect("the replaced file is back");
    assert_eq!(found("replaced"), (1, 0));
    let again = management
        .resolve_bundle("gone", "admin", false)
        .expect("closed");
    let Resolution::Closed(again) = again else {
        panic!("a closed write stays closed");
    };
    assert_eq!(again.note, gone.note, "closing again says the same");

    library.dirty.clear(&library.dirty.list());
    let mixed = management
        .resolve_bundle("mixed", "admin", false)
        .expect("asks first");
    let Resolution::Changed(paths) = mixed else {
        panic!("mixed later and unknown files ask only for the unknown");
    };
    assert_eq!(paths, vec!["Other/01.flac".to_owned()]);
    let mixed_resolutions: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_publish_resolutions WHERE bundle_id = 'mixed'",
            [],
            |row| row.get(0),
        )
        .expect("mixed resolution count");
    assert_eq!(mixed_resolutions, 0);
    assert!(library.dirty.is_empty(), "a close that asks starts no scan");
    assert_eq!(files(), on_disk, "asking writes no file");
}

/// A library folder configured through a symlinked parent takes managed
/// writes like any other: a tag edit writes the file, and a removal moves
/// it into the folder's recycle bin and lists the track as missing. A
/// folder reached through a link into another library folder takes none.
#[tokio::test]
async fn a_library_folder_reached_through_a_symlink_takes_writes() {
    use droppedneedle_library::management::models::TagEditMode;
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::removal::Mutations;
    use droppedneedle_library::tags::{TagField, read_fields};

    let (scratch, library, _music) = bare_library("lib-linked-folder").await;
    let real = scratch.to_path_buf().join("real");
    let file = plant(&real, "music/Band/LP/01.flac", "management_full.flac");
    let linked = scratch.to_path_buf().join("linked");
    std::os::unix::fs::symlink(&real, &linked).expect("link made");
    add_music_root(&library, &linked.join("music")).await;
    let track = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    scratch
        .identify
        .set_recall(ambiguous_recall(&library.identify_store, &album));
    assert_eq!(library.identification.identify_tick().await, 1);
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
    crate::common::library::operations(&library)
        .confirm_match(&album, shown_revision(&library, &album), "admin")
        .expect("match confirmed");
    let mut settings = lm::initial_settings();
    for profile in &mut settings.profiles {
        for field in &mut profile.metadata.fields {
            if droppedneedle_library::management::enrich::CREDIT_FIELDS
                .iter()
                .any(|(name, _)| *name == field.field)
            {
                field.mode = droppedneedle_kernel::runtime_config::sections::FieldMode::Disabled;
            }
        }
    }
    library
        .settings
        .store()
        .save_blocking(settings)
        .expect("settings saved");
    lm::service::LibraryManagementService::new(Arc::new(library.settings.store().clone()))
        .get_settings()
        .expect("settings normalized");

    let edit = Management::new(&library)
        .submit_tag_edit(
            TagEditRequest {
                local_track_id: track.clone(),
                mode: TagEditMode::SaveOverride,
                expected_settings_revision: lm::settings_revision(
                    &library
                        .settings
                        .store()
                        .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
                        .expect("settings read"),
                ),
                expected_policy_revision: library.core.policy_revision().expect("policy revision"),
                fields: vec![("title".to_owned(), serde_json::json!("Linked Title"))],
                idempotency_key: Some("linked-edit".to_owned()),
            },
            false,
            "admin",
        )
        .expect("edit preview");
    let edit = droppedneedle_library::management::models::PreviewHandle {
        job_id: edit.job_id,
        preview_token: edit.preview_token,
        created_at: edit.created_at,
        expires_at: edit.expires_at,
        existing: edit.existing,
    };
    assert!(management_step(&library).await, "edit planning runs");
    let applied = management_apply(&library, &edit).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert_eq!(
        read_fields(track_file(&file)).expect("tags read")[&TagField::Title],
        vec!["Linked Title".to_owned()]
    );

    let bytes = std::fs::read(&file).expect("file read");
    Mutations::new(&library)
        .remove_track_now(&track, seen_track(&library, &track), true, "admin")
        .expect("removal");
    assert!(!file.exists(), "the file left the folder");
    let binned: Vec<PathBuf> = std::fs::read_dir(real.join("music/.recycle"))
        .expect("the folder's bin")
        .map(|entry| entry.expect("entry").path().join("01.flac"))
        .collect();
    assert_eq!(binned.len(), 1, "{binned:?}");
    assert_eq!(std::fs::read(&binned[0]).expect("bin copy"), bytes);
    let availability: String =
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db opens")
            .query_row(
                "SELECT availability FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("track row");
    assert_eq!(availability, "missing");

    // A second folder reached through a link into the first leaves both
    // without managed writes: two ids would manage one set of files. Its
    // files are indexed once, under the folder saved first, and a removal
    // says why it is refused.
    let second = plant(&real, "music/Band/LP2/02.flac", "flac_full_02.flac");
    let other = scratch.to_path_buf().join("other");
    std::os::unix::fs::symlink(real.join("music"), &other).expect("link made");
    let inner = other.join("Band");
    library
        .scans
        .add_root(
            Some("inner".to_owned()),
            inner.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("root adds");
    drain_scans(&library).await;
    assert!(
        library
            .scan_store
            .track_at("inner", "LP2/02.flac")
            .unwrap()
            .is_none(),
        "the shared file is not indexed twice"
    );
    let through_link = library
        .scan_store
        .track_at("music", "Band/LP2/02.flac")
        .unwrap()
        .expect("track indexed");
    let refused = Mutations::new(&library).remove_track_now(
        &through_link,
        seen_track(&library, &through_link),
        true,
        "admin",
    );
    assert!(
        matches!(
            &refused,
            Err(droppedneedle_library::removal::MutationError::Conflict(reason))
                if reason.code == "LIBRARY_FOLDER_LEFT_OUT"
        ),
        "{refused:?}"
    );
    assert!(second.exists(), "the file stays");
}

/// Auto-recycle via `Mutations::recycle_songs` moves single songs first then
/// the remaining whole album without queuing `ALBUM_REMOVED`, enforces
/// `HolderCheck::AnyHolder` against untouched `whole`-mode accounts, handles
/// empty lists/albums cleanly, and guards against concurrent track additions
/// or moved tracks.
#[tokio::test]
async fn upkeep_recycles_single_songs_then_the_album() {
    use droppedneedle_library::removal::{ALBUM_REMOVED, MutationError, Mutations, OTHERS_HAVE_IT};

    let (_scratch, library, music) = bare_library("lib-upkeep-recycle").await;
    let f1 = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    let f2 = plant(&music, "Band/LP/02.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let t1 = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("t1 indexed");
    let t2 = library
        .scan_store
        .track_at("music", "Band/LP/02.flac")
        .unwrap()
        .expect("t2 indexed");
    let db = library.scan_store.db();
    let album: String = db
        .read_blocking("test.album", |conn| {
            conn.query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&t1],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .expect("album id");
    db.run_sql(&format!(
        "INSERT INTO auth_users (id, display_name, role, library_mode, created_at) \
           VALUES ('whole-u', 'W', 'user', 'whole', 0), ('own-u', 'O', 'user', 'own', 0); \
         INSERT INTO local_album_external_identities \
           (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
           VALUES ('{album}', 'musicbrainz', 'rg-upkeep', 'automatic', 1);"
    ))
    .expect("seed users + rg");

    let mutations = Mutations::new(&library);

    // Empty slice is a clean no-op.
    assert_eq!(mutations.recycle_songs(&album, &[], "system").unwrap(), 0);
    // Unknown album is a clean no-op.
    assert_eq!(
        mutations
            .recycle_songs("no-such-album", std::slice::from_ref(&t1), "system")
            .unwrap(),
        0
    );

    // Untouched whole-mode user blocks both whole-album and partial auto-recycle.
    assert!(matches!(
        mutations.recycle_songs(&album, &[t1.clone(), t2.clone()], "system"),
        Err(MutationError::Conflict(reason)) if reason == OTHERS_HAVE_IT
    ));
    // Partial loop skips conflicted single tracks cleanly without touching files.
    assert_eq!(
        mutations
            .recycle_songs(&album, std::slice::from_ref(&t1), "system")
            .unwrap(),
        0
    );
    assert!(f1.exists() && f2.exists());

    // Once the whole-mode user removes both songs, partial recycle moves t1 only.
    db.run_sql(&format!(
        "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
           ('whole-u', '{t1}', 'removed', 100), ('whole-u', '{t2}', 'removed', 100);"
    ))
    .expect("mark removed");
    assert_eq!(
        mutations
            .recycle_songs(&album, std::slice::from_ref(&t1), "system")
            .unwrap(),
        1
    );
    assert!(!f1.exists(), "t1 moved to recycle bin");
    assert!(f2.exists(), "t2 stayed untouched");

    // Recycling the remaining song now takes the whole-album path without queuing ALBUM_REMOVED.
    assert_eq!(
        mutations
            .recycle_songs(&album, std::slice::from_ref(&t2), "system")
            .unwrap(),
        1
    );
    assert!(!f2.exists(), "t2 moved to recycle bin");
    let album_removed_jobs = db
        .query_i64(&format!(
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = '{}'",
            ALBUM_REMOVED.name()
        ))
        .expect("count jobs");
    assert_eq!(
        album_removed_jobs, 0,
        "auto-recycle must never enqueue ALBUM_REMOVED"
    );

    // Empty album (no indexed tracks left) returns Ok(0).
    assert_eq!(
        mutations
            .recycle_songs(&album, std::slice::from_ref(&t1), "system")
            .unwrap(),
        0
    );

    // Put Back restores both removals cleanly.
    let removals = mutations.album_removals(&album).expect("removals");
    assert_eq!(removals.len(), 2);
    for removal in &removals {
        mutations
            .put_back(&album, &removal.id, "admin")
            .expect("put back");
    }
    assert!(f1.exists() && f2.exists());
}

/// Proves the three commit-time race guards on `Mutations::recycle_songs` using
/// `set_publish_hooks` between pre-check and commit:
/// 1. A new `whole`-mode account added mid-flight triggers `HolderCheck::AnyHolder`.
/// 2. A newly inserted indexed track on the album trips `Guard::Album` listing revision.
/// 3. A concurrent album move of the target track trips `Guard::Track.expected_album_id`.
#[tokio::test]
async fn upkeep_recycle_songs_publish_hook_races_refuse_atomically() {
    use droppedneedle_library::removal::{MutationError, Mutations, OTHERS_HAVE_IT};

    let (scratch, library, music) = bare_library("lib-upkeep-races").await;
    let f1 = plant(&music, "Band/LP/01.flac", "flac_full_01.flac");
    let f2 = plant(&music, "Band/LP/02.flac", "flac_full_02.flac");
    let f_other = plant(&music, "Other/EP/01.flac", "flac_cjk_01.flac");
    add_music_root(&library, &music).await;
    let t1 = library
        .scan_store
        .track_at("music", "Band/LP/01.flac")
        .unwrap()
        .expect("t1 indexed");
    let t2 = library
        .scan_store
        .track_at("music", "Band/LP/02.flac")
        .unwrap()
        .expect("t2 indexed");
    let t_other = library
        .scan_store
        .track_at("music", "Other/EP/01.flac")
        .unwrap()
        .expect("t_other indexed");
    let conn = scratch_db(&scratch);
    let album: String = conn
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&t1],
            |row| row.get(0),
        )
        .expect("album id");
    let other_album: String = conn
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&t_other],
            |row| row.get(0),
        )
        .expect("other album id");
    conn.execute_batch(&format!(
        "INSERT INTO auth_users (id, display_name, role, library_mode, created_at)
           VALUES ('own-u', 'O', 'user', 'own', 0);
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES
           ('own-u', '{t1}', 'removed', 100),
           ('own-u', '{t2}', 'removed', 100);"
    ))
    .expect("seed user");

    // 1. Concurrent new `whole`-mode holder injected after pre-check -> HolderCheck::AnyHolder refuses.
    {
        let writer = std::sync::Mutex::new(scratch_db(&scratch));
        library.publishing.set_publish_hooks(
            None,
            Some(Box::new(move |_| {
                writer
                    .lock()
                    .unwrap()
                    .execute_batch(
                        "INSERT OR IGNORE INTO auth_users (id, display_name, role, library_mode, created_at)
                           VALUES ('late-whole', 'LW', 'user', 'whole', 1);",
                    )
                    .expect("insert late whole user");
            })),
        );
        let err = Mutations::new(&library)
            .recycle_songs(&album, &[t1.clone(), t2.clone()], "system")
            .unwrap_err();
        library.publishing.set_publish_hooks(None, None);
        assert!(
            matches!(&err, MutationError::Conflict(reason) if *reason == OTHERS_HAVE_IT),
            "expected commit-time OTHERS_HAVE_IT, got: {err:?}"
        );
        assert!(f1.exists() && f2.exists(), "files stay on disk");
        assert_eq!(availability_of(&conn, &t1), "indexed");
        assert_eq!(availability_of(&conn, &t2), "indexed");
        conn.execute("DELETE FROM auth_users WHERE id = 'late-whole'", [])
            .expect("cleanup late whole user");
    }

    // 2. Newly inserted indexed track on `album` injected after pre-check -> Guard::Album refuses.
    {
        let writer = std::sync::Mutex::new(scratch_db(&scratch));
        let album_id = album.clone();
        library.publishing.set_publish_hooks(
            None,
            Some(Box::new(move |_| {
                writer
                    .lock()
                    .unwrap()
                    .execute_batch(&format!(
                        "INSERT OR IGNORE INTO local_tracks
                           (id, local_album_id, root_id, file_path, relative_path, path_hash,
                            file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                            album_title, album_title_folded, file_format, availability,
                            ingest_source, imported_at, membership_source)
                         VALUES ('t-late-arrival', '{album_id}', 'music', '/m/Band/LP/03.flac',
                                 'Band/LP/03.flac', 'h-late', 100, 1, '100:1', 'Three', 'three',
                                 'LP', 'lp', 'flac', 'indexed', 'scan', 1, 'automatic');"
                    ))
                    .expect("insert late track");
            })),
        );
        let err = Mutations::new(&library)
            .recycle_songs(&album, &[t1.clone(), t2.clone()], "system")
            .unwrap_err();
        library.publishing.set_publish_hooks(None, None);
        assert!(
            matches!(&err, MutationError::Conflict(reason) if reason.code == "REMOVAL_CHANGED"),
            "expected commit-time REMOVAL_CHANGED on late track, got: {err:?}"
        );
        assert!(f1.exists() && f2.exists(), "files stay on disk");
        assert_eq!(availability_of(&conn, &t1), "indexed");
        assert_eq!(availability_of(&conn, &t2), "indexed");
        conn.execute("DELETE FROM local_tracks WHERE id = 't-late-arrival'", [])
            .expect("cleanup late track");
    }

    // 3. Concurrent album move of `t1` during partial-album recycle: verifies
    // end-to-end moved-track refusal (seal + guard), not solely
    // `Guard::Track.expected_album_id`.
    {
        let writer = std::sync::Mutex::new(scratch_db(&scratch));
        let t1_id = t1.clone();
        let target_album = other_album.clone();
        library.publishing.set_publish_hooks(
            None,
            Some(Box::new(move |_| {
                writer
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE local_tracks SET local_album_id = ?1 WHERE id = ?2",
                        rusqlite::params![target_album, t1_id],
                    )
                    .expect("move track to other album");
            })),
        );
        // Partial recycle catches per-track REMOVAL_CHANGED and skips the track cleanly (Ok(0)).
        let recycled = Mutations::new(&library)
            .recycle_songs(&album, std::slice::from_ref(&t1), "system")
            .expect("partial recycle skips moved track cleanly");
        library.publishing.set_publish_hooks(None, None);
        assert_eq!(recycled, 0, "moved track must not be recycled");
        assert!(f1.exists() && f2.exists() && f_other.exists());
        assert_eq!(availability_of(&conn, &t1), "indexed");
    }
}
