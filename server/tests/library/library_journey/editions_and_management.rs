use super::helpers::*;

/// A best guess in Check albums names what "That's right" confirms and
/// why it is a guess; a "Looks wrong" mark lists the album for curators,
/// and confirming the guess or approving a review clears every mark.
#[tokio::test]
async fn check_albums_names_the_guess_and_settling_clears_looks_wrong() {
    let rig = Rig::start("lib-check-albums").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-g/01.flac", "flac_full_01.flac");
    plant(&music, "album-g/02.flac", "flac_full_02.flac");
    rig.recall_tagged();
    app.add_library_folder("music", &music).await;
    let track_id = rig
        .scan_store
        .track_at("music", "album-g/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track_id).await;
    let fit = tagged_release(&rig.identify_store, &album);
    rig.identified(&album, 1).await;
    let candidates = json!([{
        "candidate_key": format!("release:{}", fit.id),
        "release_group_mbid": fit.release_group_id,
        "release_mbid": fit.id,
        "album_title": "The Guess",
        "album_artist_name": "Someone Else",
        "track_evidence": [{
            "local_track_id": track_id,
            "classification": "supported",
            "evidence_kinds": ["title_and_length"],
            "recording_mbid": null,
            "release_track_mbid": null
        }],
        "score": 0.8,
        "reason_code": "CLOSE_MATCH"
    }]);
    app.seed_with(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         release_mbid, candidates_json, updated_at) \
         VALUES (?1, 'unconfirmed', 'NAMED_GROUP_DIFFERS', ?2, ?3, 1)",
        rusqlite::params![album, fit.id, candidates.to_string()],
    )
    .await;
    let title = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            &headers,
            None,
        )
        .await
        .1["title"]
        .as_str()
        .expect("album title")
        .to_owned();

    let list = |state: &'static str| async move {
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/library/unconfirmed?state={state}"),
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let body = list("unconfirmed").await;
    let row = &body["items"][0];
    assert_eq!(row["album_id"], json!(album), "{body}");
    assert_eq!(row["guess"]["title"], json!("The Guess"), "{body}");
    assert_eq!(row["guess"]["matched_files"], json!(1), "{body}");
    assert_eq!(row["file_count"], json!(2), "{body}");
    assert_eq!(
        row["reason"]["message"],
        json!(format!(
            "Your files say {title}. This fits The Guess better."
        )),
        "{body}"
    );

    let mark = format!("/api/v3/library/albums/{album}/looks-wrong");
    let (status, body) = app
        .call("PUT", &mark, &headers, Some(json!({"looks_wrong": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body = list("looks_wrong").await;
    assert_eq!(body["total"], json!(1), "{body}");
    assert_eq!(body["items"][0]["looks_wrong_count"], json!(1), "{body}");
    assert_eq!(body["items"][0]["state"], json!("unconfirmed"), "{body}");

    let edition = format!("/api/v3/library/albums/{album}/edition");
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/confirm"),
            &headers,
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("chosen"), "{body}");
    assert_eq!(body["looks_wrong_count"], json!(0), "{body}");
    assert_eq!(list("looks_wrong").await["total"], json!(0));
    assert_eq!(list("unconfirmed").await["total"], json!(0));

    // Approving a review settles the album as well.
    let (status, body) = app
        .call("PUT", &mark, &headers, Some(json!({"looks_wrong": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, candidates_json, \
         state, created_at, updated_at) VALUES ('rv-approve', ?1, 'EDITION_MERGED', ?2, 'pending', 1, 1)",
        rusqlite::params![album, candidates.to_string()],
    )
    .await;
    let (_, review) = app
        .call("GET", "/api/v3/library/reviews/rv-approve", &headers, None)
        .await;
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/rv-approve/approve",
            &headers,
            Some(json!({
                "candidate_key": format!("release:{}", fit.id),
                "expected_revision": review["row_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(list("looks_wrong").await["total"], json!(0));
}

/// A person who kept the tags or left a review for later can reopen it;
/// a review the system closed, with nobody's decision on it, cannot.
#[tokio::test]
async fn only_a_review_a_person_closed_reopens() {
    let rig = Rig::start("lib-review-reopen").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('re-artist', 'Someone', 'someone', 'person', 0, 0); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) VALUES \
         ('re-album', 'root-1', 'g-re', 'Something', 'something', 're-artist', 'manual', 0, 0); \
         INSERT INTO library_identify_reviews (id, local_album_id, reason_code, candidates_json, \
         state, created_at, updated_at) VALUES \
         ('rv-system', 're-album', 'EDITION_MERGED', '[]', 'dismissed', 1, 1), \
         ('rv-person', 're-album', 'EDITION_MERGED', '[]', 'pending', 1, 1)",
    )
    .await;
    let revision = |id: &'static str| async move {
        app.call(
            "GET",
            &format!("/api/v3/library/reviews/{id}"),
            &headers,
            None,
        )
        .await
        .1["row_revision"]
            .clone()
    };
    let reopen = |id: &'static str, revision: Value| async move {
        app.call(
            "POST",
            &format!("/api/v3/library/reviews/{id}/reopen"),
            &headers,
            Some(json!({"expected_revision": revision})),
        )
        .await
    };

    let (status, body) = reopen("rv-system", revision("rv-system").await).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("REVIEW_NOT_CLOSED"), "{body}");

    let (status, kept) = app
        .call(
            "POST",
            "/api/v3/library/reviews/rv-person/keep-tagged",
            &headers,
            Some(json!({"expected_revision": revision("rv-person").await})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    let (status, body) = reopen("rv-person", kept["row_revision"].clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("pending"), "{body}");
}

/// One edition operation: a person chooses another edition (partial
/// mapping), automatic passes leave it alone, undo takes it back, and
/// "Let DroppedNeedle choose" returns the album to its best fit.
#[tokio::test]
async fn library_journey_choose_edition() {
    const OTHER: &str = "0f6e7a1c-2b3d-4e5f-8a9b-1c2d3e4f5a6b";
    let rig = Rig::start("lib-edition").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-e/01.flac", "flac_full_01.flac");
    plant(&music, "album-e/02.flac", "flac_full_02.flac");
    // MusicBrainz also has another edition of the group holding only the
    // first song.
    rig.identify.recall_from(|facts| {
        let fit = tagged_from(facts);
        let mut other = fit.clone();
        other.id = OTHER.to_owned();
        other.tracks.truncate(1);
        other.tracks[0].id = "other-track-0".to_owned();
        RecallResult {
            releases: vec![fit, other],
            ..RecallResult::default()
        }
    });
    app.add_library_folder("music", &music).await;
    let track_id = {
        rig.scan_store
            .track_at("music", "album-e/01.flac")
            .unwrap()
            .expect("track indexed")
    };
    let album = track_album(app, &headers, &track_id).await;
    let fit = tagged_release(&rig.identify_store, &album);
    rig.identified(&album, 1).await;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let (_, body) = app.call("GET", &edition, &headers, None).await;
    assert_eq!(body["state"], json!("confirmed"), "{body}");
    assert_eq!(body["release_mbid"], json!(fit.id));

    // The plan for the current edition: both files keep their place.
    let (status, body) = app
        .call("GET", &format!("{edition}/plan"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_current"], json!(true));
    assert_eq!(
        (
            &body["kept_count"],
            &body["missing_count"],
            &body["extra_count"]
        ),
        (&json!(2), &json!(0), &json!(0)),
        "{body}"
    );
    // The plan for the smaller edition, before choosing it: one file
    // keeps its place, the other becomes an extra, nothing changes yet.
    let (status, body) = app
        .call(
            "GET",
            &format!("{edition}/plan?release_mbid={OTHER}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_current"], json!(false));
    assert_eq!(
        (
            &body["kept_count"],
            &body["missing_count"],
            &body["extra_count"]
        ),
        (&json!(1), &json!(0), &json!(1)),
        "{body}"
    );
    let unchanged = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("row");
    assert_eq!(unchanged.release_mbid.as_deref(), Some(fit.id.as_str()));

    // Choose the smaller edition: one file placed, one kept as an extra.
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": OTHER,
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["retag_files"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["extra_track_ids"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["status"]["state"], json!("chosen"));
    assert_eq!(body["status"]["undo_available"], json!(true));

    // An automatic pass never flips the choice.
    rig.reidentify(&album).await;
    rig.identified(&album, 1).await;
    let kept = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("row");
    assert_eq!(kept.release_mbid.as_deref(), Some(OTHER));

    // Undo brings back the automatic best fit.
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &headers,
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("confirmed"));
    assert_eq!(body["release_mbid"], json!(fit.id));

    // Choose again, then let DroppedNeedle choose: best fit again.
    let (status, _) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": OTHER,
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = app
        .call(
            "DELETE",
            &format!(
                "{edition}?expected_identity_revision={}",
                edition_revision(app, &headers, &album).await
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.identified(&album, 1).await;
    let back = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("row");
    assert_eq!(back.release_mbid.as_deref(), Some(fit.id.as_str()));

    // A release MusicBrainz does not know is refused with a reason.
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": "11111111-2222-4333-8444-555555555555",
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("EDITION_NOT_FOUND"));
    rig.stop().await;
}

/// An album whose files are all removed, such as one in the recycle bin,
/// is no copy acquisition may plan for: the edition plan asks for the
/// album as a whole instead of failing on the empty copy.
#[tokio::test]
async fn album_for_group_ignores_a_removed_album_with_no_indexed_files() {
    use droppedneedle_library::edition::port::EditionPlans;

    let (_scratch, library, music) = bare_library_at(
        "lib-edition-removed",
        None,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .await;
    plant(&music, "removed/01.flac", "flac_full_01.flac");
    plant(&music, "removed/02.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "removed/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let fit = tagged_release(&library.identify_store, &album);
    _scratch.identify.set_recall(RecallResult {
        releases: vec![fit],
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 1);
    let group = library
        .identify_store
        .album_identity(&album)
        .expect("identity reads")
        .expect("identity row")
        .release_group_mbid
        .expect("the release group");
    let operations = crate::common::library::operations(&library);
    assert_eq!(
        operations.album_for_group(&group).await.expect("album"),
        Some(album.clone()),
        "the copy with files is the one acquisition plans for"
    );

    library
        .scan_store
        .db()
        .run_sql(&format!(
            "UPDATE local_tracks SET availability = 'missing' WHERE local_album_id = '{album}'"
        ))
        .expect("removal runs");
    assert_eq!(
        operations.album_for_group(&group).await.expect("album"),
        None,
        "a removed album is no copy"
    );
    assert_eq!(
        EditionPlans::group_plan(&operations, None, &group)
            .await
            .expect("plan"),
        None,
        "the plan asks for the album as a whole"
    );
}

/// A custom edition sealed directly on the album: refused when the
/// release's title contradicts the files or the album moved since it was
/// read; sealed with one audit row; undone back to the release, the
/// manifest kept. A person's "leave unmanaged" survives both the seal and
/// a later "Use this edition", and undoing that choice brings the custom
/// edition back on its own manifest.
#[tokio::test]
async fn custom_edition_is_sealed_on_the_album_and_undone() {
    const OTHER: &str = "0f6e7a1c-2b3d-4e5f-8a9b-1c2d3e4f5a6b";
    let rig = Rig::start("lib-custom-direct").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let (album, fit) = identified_album(&rig, &music, "album-c").await;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let custom = format!("{edition}/custom");
    let db = app.db();
    let revision = edition_status(app, &headers, &edition).await["identity_revision"].clone();

    // A release whose title contradicts the files is refused.
    let mut renamed = fit.clone();
    renamed.id = OTHER.to_owned();
    renamed.title = "Nothing Like These Files".to_owned();
    rig.identify.set_recall(RecallResult {
        releases: vec![renamed],
        ..RecallResult::default()
    });
    let (status, body) = app
        .call(
            "POST",
            &custom,
            &headers,
            Some(json!({"release_mbid": OTHER, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_EDITION_NOT_SEALABLE"));
    rig.identify.set_recall(RecallResult {
        releases: vec![fit.clone()],
        ..RecallResult::default()
    });
    // So is an identity revision the album has moved past.
    let (status, body) = app
        .call(
            "POST",
            &custom,
            &headers,
            Some(json!({"release_mbid": fit.id, "expected_identity_revision": 999})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    let body = edition_status(app, &headers, &edition).await;
    assert_eq!(body["identity_revision"], revision);
    assert_eq!(body["edition_kind"], json!("release"));
    assert_eq!(catalog_actions(&db, &album, "custom_edition"), 0);

    let (status, body) = app
        .call(
            "POST",
            &custom,
            &headers,
            Some(json!({"release_mbid": fit.id, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["edition_kind"], json!("custom"), "{body}");
    assert_eq!(body["state"], json!("chosen"));
    assert_eq!(body["release_mbid"], Value::Null);
    assert_eq!(body["undo_available"], json!(true));
    assert_eq!(catalog_actions(&db, &album, "custom_edition"), 1);
    assert!(active_manifest(&db, &album).is_some());

    // Undo: the release is back, the custom edition no longer active, its
    // manifest kept.
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &headers,
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["release_mbid"], json!(fit.id), "{body}");
    assert_eq!(body["edition_kind"], json!("release"));
    assert_eq!(active_manifest(&db, &album), None);
    let manifests: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_custom_edition_manifests WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("manifests read");
    assert_eq!(manifests, 1);

    // With a person's "leave unmanaged": sealing and then choosing a
    // release both keep it.
    app.seed_with(EXCLUDE_BY_HAND, [&album]).await;
    let revision = edition_status(app, &headers, &edition).await["identity_revision"].clone();
    let (status, body) = app
        .call(
            "POST",
            &custom,
            &headers,
            Some(json!({"release_mbid": fit.id, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sealed = active_manifest(&db, &album).expect("custom edition active");
    assert_eq!(
        management_hold(app, &headers, &album).await["kind"],
        json!("your_choice")
    );
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": fit.id,
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(active_manifest(&db, &album), None);
    assert_eq!(
        management_hold(app, &headers, &album).await["kind"],
        json!("your_choice")
    );

    // Undoing that choice brings the custom edition back as it was.
    let revision = edition_revision(app, &headers, &album).await;
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &headers,
            Some(json!({"expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["edition_kind"], json!("custom"), "{body}");
    assert_eq!(active_manifest(&db, &album), Some(sealed));
    assert_eq!(
        management_hold(app, &headers, &album).await["kind"],
        json!("your_choice")
    );
    rig.stop().await;
}

/// "Leave unmanaged" made directly on an automatically matched album: a
/// stale revision changes nothing; otherwise the release goes, the group
/// stays as the person's choice, the album is held as their choice and a
/// queued placement is dropped. Only an admin's Undo lifts it, as only an
/// admin may "Manage it again"; a trusted user's is refused and changes
/// nothing. Undo brings the release and placements back and lifts the
/// hold, or keeps a hold the person had set before.
/// "Manage it again" lifts it too.
#[tokio::test]
async fn leave_unmanaged_on_the_album_and_undo() {
    let rig = Rig::start("lib-leave-direct").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let (album, fit) = identified_album(&rig, &music, "album-l").await;
    let track = rig
        .scan_store
        .track_at("music", "album-l/01.flac")
        .unwrap()
        .expect("track indexed");
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let leave = format!("{edition}/leave-unmanaged");
    let db = app.db();
    let identity = || {
        db.query_row(
            "SELECT decision_source, release_group_mbid, release_mbid, row_revision \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .expect("identity reads")
    };
    let matched = identity();
    assert_eq!(matched.0, "automatic");
    let revision = matched.3;

    let (status, body) = app
        .call(
            "POST",
            &leave,
            &headers,
            Some(json!({"expected_identity_revision": revision + 1})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    assert_eq!(identity(), matched);
    assert_eq!(management_hold(app, &headers, &album).await, Value::Null);
    assert_eq!(catalog_actions(&db, &album, "leave_unmanaged"), 0);

    app.seed_with(
        "INSERT INTO library_edition_remap_queue \
         (local_album_id, release_mbid, queued_at, attempts, not_before_at, origin) \
         VALUES (?1, ?2, 0, 0, 1e15, 'album_pin')",
        rusqlite::params![album, fit.id],
    )
    .await;
    // The match waits in Unconfirmed matches; the person's word settles it.
    let match_state = || {
        use rusqlite::OptionalExtension as _;
        db.query_row(
            "SELECT state FROM library_album_match_state WHERE local_album_id = ?1",
            [&album],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .expect("match state reads")
    };
    app.seed_with(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         release_mbid, candidates_json, updated_at) \
         VALUES (?1, 'unconfirmed', 'CLOSE_CALL', ?2, '[]', 1)",
        rusqlite::params![album, fit.id],
    )
    .await;
    let (status, body) = app
        .call(
            "POST",
            &leave,
            &headers,
            Some(json!({"expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["release_mbid"], Value::Null, "{body}");
    assert_eq!(body["edition_kind"], json!("group_only"));
    assert_eq!(body["state"], json!("chosen"));
    assert_eq!(body["placing"], Value::Null);
    let left = identity();
    assert_eq!(
        (left.0.as_str(), left.1.as_str(), left.2.as_deref()),
        ("manual", matched.1.as_str(), None)
    );
    assert_eq!(placement(&db, &track).0, None);
    assert_eq!(match_state(), None);
    assert_eq!(
        management_hold(app, &headers, &album).await["kind"],
        json!("your_choice")
    );
    assert_eq!(catalog_actions(&db, &album, "leave_unmanaged"), 1);

    // A trusted user may not lift it.
    let trusted = app.login_user("tris").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", trusted.user_id),
            &headers,
            Some(json!({"role": "trusted"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &[("authorization", trusted.authorization.as_str())],
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("FORBIDDEN"));
    assert_eq!(identity(), left);
    assert_eq!(
        management_hold(app, &headers, &album).await["kind"],
        json!("your_choice")
    );

    // Undo: the release and its placements are back, the hold is lifted.
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &headers,
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["release_mbid"], json!(fit.id), "{body}");
    assert_eq!(placement(&db, &track).0.as_deref(), Some(fit.id.as_str()));
    assert_eq!(match_state().as_deref(), Some("unconfirmed"));
    assert_eq!(management_hold(app, &headers, &album).await, Value::Null);

    // A hold the person set before stays through the undo, which a trusted
    // user may then make since it lifts nothing, and "Manage it again"
    // lifts it.
    app.seed_with(EXCLUDE_BY_HAND, [&album]).await;
    let (status, body) = app
        .call(
            "POST",
            &leave,
            &headers,
            Some(json!({"expected_identity_revision": identity().3})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &[("authorization", trusted.authorization.as_str())],
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hold = management_hold(app, &headers, &album).await;
    assert_eq!(hold["kind"], json!("your_choice"), "{hold}");
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album}/management/re-enable"),
            &headers,
            Some(json!({"expected_exclusion_revision": hold["exclusion_revision"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reenabled"], json!(true));
    assert_eq!(management_hold(app, &headers, &album).await, Value::Null);
    rig.stop().await;
}

/// The edition status says what happens next: while the chosen edition's
/// files are placed (and how often MusicBrainz failed), while the album is
/// identified again after "Let DroppedNeedle choose", the kind of edition
/// and its revision, and that nothing writes the files by itself in a
/// folder managed by hand. In a folder managed automatically the app
/// writes a chosen edition's files by itself, unless the album is left
/// unmanaged, parked, waiting on a person or taken over; right after a
/// choice that write is still to happen.
#[tokio::test]
async fn edition_status_says_what_happens_next() {
    let rig = Rig::start("lib-edition-status").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let (album, fit) = identified_album(&rig, &music, "album-s").await;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let status = || edition_status(app, &headers, &edition);

    let body = status().await;
    assert_eq!(body["release_mbid"], json!(fit.id), "{body}");
    assert_eq!(body["edition_kind"], json!("release"));
    assert!(body["identity_revision"].as_i64() > Some(0), "{body}");
    assert_eq!(body["placing"], Value::Null);
    assert_eq!(body["identifying"], json!(false));
    assert_eq!(body["files_by_itself"], json!(false), "a manual folder");
    assert_eq!(body["writing"], json!(false));

    // A remap row seeded with a far-off `not_before_at`, so the loop never
    // takes it: placing, then waiting on MusicBrainz, then done.
    app.seed_with(
        "INSERT INTO library_edition_remap_queue \
         (local_album_id, release_mbid, queued_at, attempts, not_before_at, origin) \
         VALUES (?1, ?2, 0, 0, 1e15, 'album_pin')",
        rusqlite::params![album, fit.id],
    )
    .await;
    assert_eq!(status().await["placing"], json!({"attempts": 0}));
    app.seed_with(
        "UPDATE library_edition_remap_queue SET attempts = 1 WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    assert_eq!(status().await["placing"], json!({"attempts": 1}));
    app.seed_with(
        "DELETE FROM library_edition_remap_queue WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    assert_eq!(status().await["placing"], Value::Null);

    // "Let DroppedNeedle choose" while identification is held: the job
    // stays open and the status says so until it has run.
    rig.hold_identification().await;
    let (code, body) = app
        .call(
            "DELETE",
            &format!(
                "{edition}?expected_identity_revision={}",
                edition_revision(app, &headers, &album).await
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["identifying"], json!(true), "{body}");
    assert_eq!(status().await["identifying"], json!(true));
    rig.release_identification();
    rig.identified(&album, 1).await;
    assert_eq!(status().await["identifying"], json!(false));

    // The same album in a folder managed automatically.
    activate_automatic_folder(app, &headers, false).await;
    let (status, body) = app.call("GET", &edition, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["files_by_itself"], json!(true), "{body}");

    app.seed_with(
        "INSERT INTO library_management_exclusions \
         (local_album_id, reason, excluded_by_user_id, excluded_at) \
         SELECT ?1, 'user', id, 0 FROM auth_users WHERE role = 'admin' LIMIT 1",
        [&album],
    )
    .await;
    let (_, body) = app.call("GET", &edition, &headers, None).await;
    assert_eq!(body["files_by_itself"], json!(false), "{body}");
    assert_eq!(body["writing"], json!(false));
    app.seed_with(
        "DELETE FROM library_management_exclusions WHERE local_album_id = ?1",
        [&album],
    )
    .await;

    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": fit.id,
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"]["files_by_itself"], json!(true), "{body}");
    assert_eq!(body["status"]["writing"], json!(true), "{body}");
    let status = || async {
        let (code, body) = app.call("GET", &edition, &headers, None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        body
    };
    let writes = |body: &Value| (body["files_by_itself"].clone(), body["writing"].clone());

    // Parked, or waiting on a preview a person must look at: nothing is
    // about to be written.
    app.seed_with(
        "UPDATE library_management_automatic_queue SET not_before_at = 1000000000000000000, \
         last_reason_code = 'MANAGEMENT_FAILED' WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    assert_eq!(writes(&status().await), (json!(true), json!(false)));
    app.seed_with(
        "UPDATE library_management_automatic_queue SET not_before_at = 1e12, \
         last_reason_code = 'PREVIEW_BLOCKED' WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    assert_eq!(writes(&status().await), (json!(true), json!(false)));

    // The app stepped back from the album: it writes nothing until the
    // album is handed back, and a hand-back on its way counts as done.
    app.seed_with(
        "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         VALUES (?1, 'files_changed', 0)",
        [&album],
    )
    .await;
    assert_eq!(writes(&status().await), (json!(false), json!(false)));
    app.seed_with(
        "UPDATE library_album_takeovers SET handed_back_at = 1, hand_back_retry_at = 1000000000000000 \
         WHERE local_album_id = ?1",
        [&album],
    ).await;
    assert_eq!(status().await["files_by_itself"], json!(true));
    app.seed_with(
        "DELETE FROM library_album_takeovers WHERE local_album_id = ?1",
        [&album],
    )
    .await;

    // A custom edition, where the folder does not manage custom editions
    // by itself.
    app.seed(&format!(
        "UPDATE local_album_external_identities SET release_mbid = NULL, \
         row_revision = row_revision + 1 WHERE local_album_id = '{album}'; \
         INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
         release_group_mbid, album_title, album_artist_name, source_album_revision, \
         input_revision, content_hash, sealed_by_user_id, sealed_at) \
         SELECT 'manifest-1', '{album}', 1, '{group}', 'Sealed', 'Sealed', 1, 'input', 'hash', \
         id, 0 FROM auth_users WHERE role = 'admin' LIMIT 1; \
         INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id, \
         source_track_revision, stat_revision, tag_revision, title, artist_name, album_title, \
         album_artist_name, disc_number, track_number) SELECT 'manifest-1', rowid, id, 1, 's', \
         't', 'Sealed', 'Sealed', 'Sealed', 'Sealed', 1, rowid FROM local_tracks \
         WHERE local_album_id = '{album}' AND availability = 'indexed'; \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at) \
         VALUES ('{album}', 'manifest-1', 0);",
        group = fit.release_group_id,
    ))
    .await;
    let body = status().await;
    assert_eq!(body["edition_kind"], json!("custom"), "{body}");
    assert_eq!(writes(&body), (json!(false), json!(false)));
    // Where the folder manages custom editions by itself, it writes this one.
    activate_automatic_folder(app, &headers, true).await;
    assert_eq!(status().await["files_by_itself"], json!(true));
    // A manifest that lists only some of the album's files is no custom
    // edition to the worker: it waits for a release, and so does the status.
    app.seed(&format!(
        "INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
         release_group_mbid, album_title, album_artist_name, source_album_revision, \
         input_revision, content_hash, sealed_by_user_id, sealed_at) \
         SELECT 'manifest-2', '{album}', 2, '{group}', 'Sealed', 'Sealed', 1, 'input', 'hash-2', \
         id, 0 FROM auth_users WHERE role = 'admin' LIMIT 1; \
         INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id, \
         source_track_revision, stat_revision, tag_revision, title, artist_name, album_title, \
         album_artist_name, disc_number, track_number) SELECT 'manifest-2', 0, id, 1, 's', \
         't', 'Sealed', 'Sealed', 'Sealed', 'Sealed', 1, 1 FROM local_tracks \
         WHERE local_album_id = '{album}' AND availability = 'indexed' LIMIT 1; \
         UPDATE library_custom_edition_active SET manifest_id = 'manifest-2' \
         WHERE local_album_id = '{album}';",
        group = fit.release_group_id,
    ))
    .await;
    let body = status().await;
    assert_eq!(body["edition_kind"], json!("custom"), "{body}");
    assert_eq!(writes(&body), (json!(false), json!(false)));
    app.seed_with(
        "DELETE FROM library_custom_edition_active WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    // Only a release group: nothing is written until a release is chosen.
    let body = status().await;
    assert_eq!(body["edition_kind"], json!("group_only"), "{body}");
    assert_eq!(writes(&body), (json!(false), json!(false)));

    // An unconfirmed match waits for a person before anything is written.
    app.seed_with(
        "UPDATE local_album_external_identities SET release_mbid = ?2, \
         row_revision = row_revision + 1 WHERE local_album_id = ?1",
        [&album, &fit.id],
    )
    .await;
    assert_eq!(status().await["files_by_itself"], json!(true));
    app.seed_with(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at) \
         VALUES (?1, 'unconfirmed', 'LOOSE_MATCH', 0)",
        [&album],
    )
    .await;
    assert_eq!(writes(&status().await), (json!(false), json!(false)));
    app.seed_with(
        "DELETE FROM library_album_match_state WHERE local_album_id = ?1",
        [&album],
    )
    .await;

    // An edition with no track for one of the files: that file can never
    // be written from it, so once the files are placed nothing is written
    // by itself.
    let mut other = fit.clone();
    other.id = "3e4f5a6b-7c8d-4e9f-8a0b-1c2d3e4f5a6b".to_owned();
    other.tracks[1].id = "other-track-1".to_owned();
    other.tracks[1].recording_id = "c3d4e5f6-0000-4000-8000-000000000002".to_owned();
    other.tracks[1].length_ms = other.tracks[1].length_ms.map(|length| length + 45_000);
    rig.identify.set_recall(RecallResult {
        releases: vec![fit.clone(), other.clone()],
        ..RecallResult::default()
    });
    let (code, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": other.id,
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let body = app
        .until("the files are placed", || async {
            let body = status().await;
            (body["placing"].is_null() && body["identifying"] == json!(false)).then_some(body)
        })
        .await;
    assert_eq!(body["release_mbid"], json!(other.id), "{body}");
    assert_eq!(writes(&body), (json!(false), json!(false)), "{body}");
    rig.stop().await;
}

/// A management preview and a dry run take the policy revision the
/// library settings page shows, right after a folder is saved there. Once
/// a rule changes, the old revision is refused.
#[tokio::test]
async fn management_previews_take_the_settings_policy_revision() {
    let started = TestApp::start("lib-mgmt-revision").await;
    let app = &started;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");

    let library = "/api/v3/settings/library";
    let save_library = |roots: Value| async move {
        let (status, mut settings) = app.call("GET", library, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{settings}");
        let revision = settings["policy_revision"].clone();
        settings["library_roots"] = roots;
        let (status, body) = app
            .call(
                "PUT",
                library,
                &headers,
                Some(json!({"settings": settings, "expected_policy_revision": revision})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["policy_revision"]
            .as_str()
            .expect("policy revision")
            .to_owned()
    };
    let root = |rules: Value| {
        json!([{
            "id": "music",
            "label": "Music",
            "path": music.to_string_lossy(),
            "policy": "automatic",
            "rules": rules,
        }])
    };
    let saved = save_library(root(json!([]))).await;
    let (status, shown) = app.call("GET", library, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    let policy = shown["policy_revision"].clone();
    assert_eq!(policy, json!(saved));

    let (status, mut management) = app
        .call("GET", "/api/v3/settings/library-management", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{management}");
    let settings_revision = management["settings_revision"].clone();
    let preview = |policy: Value| {
        let body = json!({
            "selection": {"kind": "roots", "ids": ["music"]},
            "profile_id": droppedneedle_library::management::settings::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
            "expected_settings_revision": settings_revision.clone(),
            "expected_policy_revision": policy,
        });
        async move {
            app.call(
                "POST",
                "/api/v3/library/management/previews",
                &headers,
                Some(body),
            )
            .await
        }
    };
    let (status, body) = preview(policy.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    if let Some(fields) = management.as_object_mut() {
        fields.remove("settings_revision");
    }
    management["root_assignments"] = json!([{
        "root_id": "music",
        "profile_id": droppedneedle_library::management::settings::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
        "enabled": true,
        "automatic_scan_discovered": true,
    }]);
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/settings/library-management/activation-previews",
            &headers,
            Some(json!({
                "root_id": "music",
                "settings": management,
                "expected_settings_revision": settings_revision.clone(),
                "expected_policy_revision": policy.clone(),
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    save_library(root(json!([
        {"id": "live", "relative_path": "Live", "policy": "excluded"}
    ])))
    .await;
    let (status, body) = preview(policy).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("library folders"), "{body}");
    started.stop().await;
}

/// An album nobody matched, in a folder that keeps its own tags, says the
/// folder is why: identification never runs there by itself. One with a
/// file under a folder that identifies does not.
#[tokio::test]
async fn an_unmatched_album_in_a_keep_tags_folder_says_why() {
    let rig = Rig::start("lib-edition-keep-tags").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-k/01.flac", "flac_full_01.flac");
    plant(&music, "album-k/02.flac", "flac_full_02.flac");
    let library = "/api/v3/settings/library";
    let (status, mut settings) = app.call("GET", library, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    let revision = settings["policy_revision"].clone();
    settings["library_roots"] = json!([{
        "id": "music",
        "path": music.to_string_lossy(),
        "label": "music",
        "policy": "local_metadata",
    }]);
    let (status, body) = app
        .call(
            "PUT",
            library,
            &headers,
            Some(json!({"settings": settings, "expected_policy_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let album = app
        .until("the album is indexed", || {
            let album = rig
                .scan_store
                .track_at("music", "album-k/01.flac")
                .unwrap()
                .and_then(|track| rig.scan_store.album_for_track(&track).unwrap());
            async move { album }
        })
        .await;
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/edition"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("unidentified"), "{body}");
    assert_eq!(body["reason"]["code"], json!("FOLDER_KEEPS_TAGS"), "{body}");
    assert_eq!(body["edition_kind"], json!("none"));
    assert_eq!(body["identity_revision"], json!(0));

    let second = app
        .until("the second file is indexed", || {
            let track = rig.scan_store.track_at("music", "album-k/02.flac").unwrap();
            async move { track }
        })
        .await;
    assert_eq!(
        rig.scan_store.album_for_track(&second).unwrap().as_ref(),
        Some(&album)
    );
    app.seed_with(
        "UPDATE local_tracks SET applied_policy = 'automatic' WHERE id = ?1",
        [&second],
    )
    .await;
    let (_, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/edition"),
            &headers,
            None,
        )
        .await;
    assert_eq!(body["reason"]["code"], json!("UNIDENTIFIED"), "{body}");
    rig.stop().await;
}

/// The plan of another edition names a file that is another version of one
/// of its tracks (same title and artist, 45 s longer, another recording)
/// instead of listing it as an extra beside a missing track, still counts
/// that track missing, and carries the edition's facts and the files'
/// lengths. It pairs one file with one track: two files that could both be
/// another version of one missing track are both extras. Any signed-in
/// user reads the album's own plan; planning another release and searching
/// for one are for curators.
#[tokio::test]
async fn edition_plan_pairs_another_version() {
    const OTHER: &str = "0f6e7a1c-2b3d-4e5f-8a9b-1c2d3e4f5a6b";
    const PAIRED: &str = "2c3d4e5f-6a7b-4c8d-9e0f-1a2b3c4d5e6f";
    const STRANGER: &str = "7a8b9c0d-1e2f-4a3b-8c4d-5e6f7a8b9c0d";
    let rig = Rig::start("lib-edition-plan").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let (album, fit) = identified_album(&rig, &music, "album-p").await;
    let mut other = fit.clone();
    other.id = OTHER.to_owned();
    other.date = Some("2004-05-01".to_owned());
    other.country = Some("GB".to_owned());
    other.tracks[1].id = "other-track-1".to_owned();
    other.tracks[1].recording_id = "a1b2c3d4-0000-4000-8000-000000000002".to_owned();
    other.tracks[1].length_ms = other.tracks[1].length_ms.map(|length| length + 45_000);
    rig.identify.set_recall(RecallResult {
        releases: vec![fit.clone(), other.clone()],
        ..RecallResult::default()
    });
    let plan = format!("/api/v3/library/albums/{album}/edition/plan");
    let (status, body) = app
        .call(
            "GET",
            &format!("{plan}?release_mbid={OTHER}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["kept_count"],
            &body["missing_count"],
            &body["other_version_count"],
            &body["extra_count"],
        ),
        (&json!(1), &json!(1), &json!(1), &json!(0)),
        "{body}"
    );
    let second = body["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|file| file["fate"] != json!("keep"))
        .expect("the unplaced file");
    assert_eq!(second["fate"], json!("other_version"), "{body}");
    assert_eq!(
        (&second["edition_disc_number"], &second["edition_position"]),
        (
            &json!(other.tracks[1].disc),
            &json!(other.tracks[1].position)
        )
    );
    assert!(second["length_ms"].as_u64() > Some(0), "{body}");
    assert_eq!(body["edition"]["date"], json!("2004-05-01"));
    assert_eq!(body["edition"]["country"], json!("GB"));
    assert_eq!(body["same_album"], json!(true));

    // The same title by another artist, on another album: not another
    // version, just a file the edition has no track for.
    let mut stranger = other.clone();
    stranger.id = STRANGER.to_owned();
    stranger.release_group_id = "5d6e7f80-1a2b-4c3d-8e9f-0a1b2c3d4e5f".to_owned();
    stranger.tracks[1].artists = vec![CreditedArtist {
        id: "0e1f2a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b".to_owned(),
        name: "Someone Else".to_owned(),
        sort_name: None,
        join: String::new(),
        disambiguation: None,
    }];
    rig.identify.set_recall(RecallResult {
        releases: vec![fit.clone(), other.clone(), stranger],
        ..RecallResult::default()
    });
    let (status, body) = app
        .call(
            "GET",
            &format!("{plan}?release_mbid={STRANGER}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["other_version_count"], &body["extra_count"]),
        (&json!(0), &json!(1)),
        "{body}"
    );
    assert_eq!(body["same_album"], json!(false), "{body}");

    let user = app.login_user("plain").await;
    let user_headers = [("authorization", user.authorization.as_str())];
    let (status, body) = app.call("GET", &plan, &user_headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kept_count"], json!(2), "{body}");
    let (status, body) = app
        .call(
            "GET",
            &format!("{plan}?release_mbid={OTHER}"),
            &user_headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let search = format!("/api/v3/library/albums/{album}/reidentification/releases?title=Album");
    let (status, body) = app.call("GET", &search, &user_headers, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let trusted = app.login_user("tris").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", trusted.user_id),
            &headers,
            Some(json!({"role": "trusted"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "GET",
            &search,
            &[("authorization", trusted.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Two files (a 4:11 and a 6:02 cut, say) that could both be another
    // version of the same missing track: neither is, and both stay files
    // the edition has no track for.
    plant(&music, "album-v/01.flac", "flac_full_01.flac");
    plant(&music, "album-v/02.flac", "flac_full_02.flac");
    plant(&music, "album-v/03.flac", "flac_full_02.flac");
    rig.hold_identification().await;
    app.scan_library().await;
    let tracks: Vec<String> = ["01", "02", "03"]
        .iter()
        .map(|name| {
            rig.scan_store
                .track_at("music", &format!("album-v/{name}.flac"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album = rig
        .scan_store
        .album_for_track(&tracks[0])
        .unwrap()
        .expect("album");
    for track in &tracks {
        assert_eq!(
            rig.scan_store.album_for_track(track).unwrap().as_ref(),
            Some(&album)
        );
    }
    let mut paired = tagged_release(&rig.identify_store, &album);
    let mut seen = std::collections::HashSet::new();
    paired
        .tracks
        .retain(|track| seen.insert(track.title.clone()));
    assert_eq!(paired.tracks.len(), 2, "one track per song");
    paired.id = PAIRED.to_owned();
    let second = paired
        .tracks
        .iter_mut()
        .find(|track| track.position == 2)
        .expect("the second track");
    second.id = "other-track-2".to_owned();
    second.recording_id = "b2c3d4e5-0000-4000-8000-000000000002".to_owned();
    second.length_ms = second.length_ms.map(|length| length + 45_000);
    rig.identify.set_recall(RecallResult {
        releases: vec![paired],
        ..RecallResult::default()
    });
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}/edition/plan?release_mbid={PAIRED}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["kept_count"],
            &body["missing_count"],
            &body["other_version_count"],
            &body["extra_count"],
        ),
        (&json!(1), &json!(1), &json!(0), &json!(2)),
        "two files for one track: {body}"
    );
    rig.stop().await;
}

/// Catalog corrections end to end: split a track off, find it still there
/// after a rescan, reset it back to the original album, merge a copy in
/// with its chosen edition following it, and merge a duplicate artist.
/// Applies refuse a token that does not match, and a replayed key returns
/// the first result. After a merge, the old album and artist ids still open
/// the survivor.
#[tokio::test]
async fn library_journey_catalog_corrections() {
    let rig = Rig::start("lib-corrections").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "a/01.flac", "flac_full_01.flac");
    plant(&music, "a/02.flac", "flac_full_02.flac");
    plant(&music, "b/01.flac", "flac_full_01.flac");
    // Nothing is scripted at MusicBrainz, so identification is held: the
    // journey is about what a person does with the album.
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let scan = || async {
        app.scan_library().await;
    };
    scan().await;
    let store = &rig.scan_store;
    let a1 = store.track_at("music", "a/01.flac").unwrap().expect("a/01");
    let a2 = store.track_at("music", "a/02.flac").unwrap().expect("a/02");
    let b1 = store.track_at("music", "b/01.flac").unwrap().expect("b/01");
    let album_a = store.album_for_track(&a1).unwrap().expect("album a");
    let album_b = store.album_for_track(&b1).unwrap().expect("album b");
    assert_ne!(album_a, album_b, "copies in two folders are two albums");
    // One person added album A, another asked for it.
    app.seed(&format!(
        "{} INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('h', '{album_a}', 'added', 10), ('q', '{album_a}', 'asked', 10);",
        people(&["h", "q", "q2", "r", "m", "r2", "r3", "p"])
    ))
    .await;
    let db = app.db();

    // Split track 2 off album A.
    let selection = json!({"track_ids": [a2], "title": "Bonus"});
    let (status, preview) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album_a}/split-preview"),
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["automatic_groups"][0]["created"], json!(true));
    assert_eq!(preview["automatic_groups"][0]["title"], json!("Bonus"));
    assert_eq!(
        store.album_for_track(&a2).unwrap().as_deref(),
        Some(album_a.as_str()),
        "a preview changes nothing"
    );
    let token = preview["preview_token"].as_str().expect("token").to_owned();
    let split = format!("/api/v3/library/albums/{album_a}/split");
    let mut apply = selection.clone();
    apply["preview_token"] = json!("1.0000");
    let (status, body) = app.call("POST", &split, &headers, Some(apply)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("PREVIEW_EXPIRED"));
    let mut apply = selection.clone();
    apply["preview_token"] = json!(token);
    apply["idempotency_key"] = json!("split-1");
    let (status, applied) = app
        .call("POST", &split, &headers, Some(apply.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let album_new = applied["target_album_id"]
        .as_str()
        .expect("new album")
        .to_owned();
    assert_eq!(
        store.album_for_track(&a2).unwrap().as_deref(),
        Some(album_new.as_str())
    );
    assert_eq!(
        libraries_holding(&db, &album_new),
        ["h added"],
        "the song takes its album to whoever added it; an ask stays behind"
    );
    let (status, replay) = app.call("POST", &split, &headers, Some(apply)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["target_album_id"], json!(album_new));

    // A rescan keeps the manual grouping.
    scan().await;
    assert_eq!(
        store.album_for_track(&a2).unwrap().as_deref(),
        Some(album_new.as_str())
    );

    // Reset grouping sends the track back to album A; the split album is
    // retired into it.
    app.seed(&format!(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('q2', '{album_new}', 'asked', 10), ('r', '{album_new}', 'removed', 10);"
    ))
    .await;
    let selection = json!({"track_ids": [a2]});
    let (status, preview) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album_new}/reset-grouping-preview"),
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["automatic_groups"][0]["local_album_id"],
        json!(album_a)
    );
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album_new}/reset-grouping"),
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        store.album_for_track(&a2).unwrap().as_deref(),
        Some(album_a.as_str())
    );
    let retired_into = |album: &str| -> Option<String> {
        db.query_row(
            "SELECT retired_into_album_id FROM local_albums WHERE id = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album row")
    };
    assert_eq!(retired_into(&album_new).as_deref(), Some(album_a.as_str()));
    assert_eq!(
        libraries_holding(&db, &album_a),
        ["h added", "q asked", "q2 asked"],
        "an ask moves with the retired album; a removal does not"
    );
    assert_eq!(
        libraries_holding(&db, &album_new),
        ["h added", "r removed"],
        "the retired album keeps what it had but the ask"
    );

    // Album B carries a chosen edition, album A none: merging B into A
    // moves the edition onto A.
    const CHOSEN: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    app.seed(&format!(
        "DELETE FROM local_track_external_identities; \
         DELETE FROM local_album_external_identities; \
         INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
         release_mbid, decision_source, selected_at) VALUES ('{album_b}', \
         '11111111-2222-4333-8444-555555555555', '{CHOSEN}', 'manual', 1);"
    ))
    .await;
    // Someone favorited album B and played it; both follow the merge.
    app.seed(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'album', '{album_b}', 1); \
         INSERT INTO catalog_user_favorite_names (user_id, item_kind, item_id, display_name) \
         VALUES ('listener', 'album', '{album_b}', 'Album B'); \
         INSERT INTO library_play_history (id, user_id, local_album_id, track_name, \
         artist_name, played_at) VALUES ('play-1', 'listener', '{album_b}', 'Song', \
         'Artist', 1767225600000); \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('m', '{album_b}', 'added', 10), ('r2', '{album_a}', 'removed', 5), \
         ('r2', '{album_b}', 'added', 10), ('r3', '{album_a}', 'removed', 20), \
         ('r3', '{album_b}', 'added', 10), ('p', '{album_a}', 'asked', 10), \
         ('p', '{album_b}', 'added', 10);"
    ))
    .await;
    let selection = json!({"track_ids": [b1], "target_album_id": album_a});
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/albums/merge-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["aliases"], json!([album_b]));
    assert_eq!(preview["edition_changes"][0]["change"], json!("moved"));
    // The preview was for "detach"; applying it as "retain" is refused.
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let mut other_choice = apply.clone();
    other_choice["identity_choice"] = json!("retain_manual");
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/albums/merge",
            &headers,
            Some(other_choice),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/albums/merge",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (favorite, played): (String, String) = db
        .query_row(
            "SELECT (SELECT item_id FROM catalog_user_favorite_names WHERE user_id = 'listener' \
             AND display_name = 'Album B'), \
             (SELECT local_album_id FROM library_play_history WHERE id = 'play-1')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("references");
    assert_eq!(
        (favorite.as_str(), played.as_str()),
        (album_a.as_str(), album_a.as_str())
    );
    assert_eq!(
        store.album_for_track(&b1).unwrap().as_deref(),
        Some(album_a.as_str())
    );
    assert_eq!(retired_into(&album_b).as_deref(), Some(album_a.as_str()));
    assert_eq!(
        libraries_holding(&db, &album_a),
        [
            "h added",
            "m added",
            "p added",
            "q asked",
            "q2 asked",
            "r2 added",
            "r3 removed"
        ],
        "the merged album joins its holders' libraries over a removal older than it \
         and over an ask, never over a newer removal"
    );
    let pinned: String = db
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album_a],
            |row| row.get(0),
        )
        .expect("edition moved to album a");
    assert_eq!(pinned, CHOSEN);

    // The merged album's old id opens the survivor, with its tracks.
    let (status, survivor) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album_a}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{survivor}");
    let (status, old) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album_b}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{old}");
    assert_eq!(old["id"], json!(album_a));
    assert_eq!(old["title"], survivor["title"]);
    let (status, tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album_b}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let (_, survivor_tracks) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album_a}/tracks"),
            &headers,
            None,
        )
        .await;
    assert_eq!(tracks, survivor_tracks);
    assert!(
        tracks["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|track| track["id"] == json!(b1)))
    );

    // Two artists that are the same person: merge one into the other.
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('artist-keep', 'Same', 'same', 'person', 1, 1), \
         ('artist-dupe', 'Same.', 'same.', 'person', 1, 1); \
         INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('someone', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('someone', 'artist', 'artist-dupe', 1);",
    )
    .await;
    let selection = json!({
        "source_artist_ids": ["artist-keep", "artist-dupe"],
        "surviving_artist_id": "artist-keep",
        "expected_revisions": {"artist-keep": 1, "artist-dupe": 1},
    });
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/artists/merge-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["reference_counts"]["favorites"], json!(1));
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    apply["idempotency_key"] = json!("artist-merge-1");
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/artists/merge",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["retired_artist_ids"], json!(["artist-dupe"]));
    let (retired, favorite): (Option<String>, String) = db
        .query_row(
            "SELECT (SELECT retired_into_artist_id FROM local_artists WHERE id = 'artist-dupe'), \
             (SELECT item_id FROM catalog_user_favorites WHERE user_id = 'someone')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("merged artist");
    assert_eq!(retired.as_deref(), Some("artist-keep"));
    assert_eq!(favorite, "artist-keep");

    // The merged artist's old id opens the survivor and its albums.
    let (status, old) = app
        .call("GET", "/api/v3/library/artists/artist-dupe", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{old}");
    assert_eq!(old["id"], json!("artist-keep"));
    let (status, albums) = app
        .call(
            "GET",
            "/api/v3/library/artists/artist-dupe/albums",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{albums}");
    let (_, survivor_albums) = app
        .call(
            "GET",
            "/api/v3/library/artists/artist-keep/albums",
            &headers,
            None,
        )
        .await;
    assert_eq!(albums, survivor_albums);
    rig.stop().await;
}

/// A management preview's token and an activation dry run's token confirm
/// only for the administrator who made them: another administrator who
/// sends them is refused as an invalid token. They stay good until the
/// preview's own expiry, not for a fixed 15 minutes.
#[tokio::test]
async fn a_management_token_confirms_only_for_its_admin_until_the_preview_expires() {
    use crate::common::auth::{test_principal, with_test_principal};
    use axum::body::Body;
    use axum::http::Request;
    use droppedneedle_auth::users::roles::{Role, SessionKind};
    use droppedneedle_kernel::clock::Clock;
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::management::settings as lm;
    use tower::ServiceExt as _;

    let clock = Arc::new(ManualClock::at(
        droppedneedle_kernel::clock::SystemClock.now_ms(),
    ));
    let (scratch, library, music) =
        bare_library_at("lib-management-tokens", None, clock.clone()).await;
    plant(&music, "incoming/track.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/track.flac")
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
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
             ('admin-a', 'Ann', 'admin', 0), ('admin-b', 'Bob', 'admin', 0)",
        )
        .expect("admin rows");
    crate::common::library::operations(&library)
        .confirm_match(&album, shown_revision(&library, &album), "admin-a")
        .expect("match confirmed");
    let shown = library
        .management_settings
        .get_settings()
        .expect("settings read");
    let (settings, revision) = (shown.settings, shown.settings_revision);
    let policy = library.core.policy_revision().expect("policy revision");

    let services = crate::common::library::services(&library);
    let signed_in = |user: &str| {
        with_test_principal(
            droppedneedle_library::http::management::routes()
                .merge(droppedneedle_library::http::management_tools::routes())
                .with_state(services.clone())
                .into_router(),
            test_principal(
                user,
                Role::Admin,
                &format!("sess-{user}"),
                SessionKind::Standard,
            ),
        )
    };
    let (ann, bob) = (signed_in("admin-a"), signed_in("admin-b"));
    let call = |app: &axum::Router, uri: &str, body: Value| {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request builds");
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.expect("router answers");
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, json)
        }
    };

    let (status, preview) = call(
        &ann,
        "/api/v3/library/management/previews",
        json!({
            "selection": {"kind": "albums", "ids": [album]},
            "profile_id": lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
            "expected_settings_revision": revision,
            "expected_policy_revision": policy,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(management_step(&library).await, "planning runs");
    let job = preview["job_id"].as_str().expect("job").to_owned();

    let mut proposed = settings;
    proposed
        .root_assignments
        .retain(|assignment| assignment.root_id != "music");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            profile_id: Some(lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID.to_owned()),
            enabled: true,
            automatic_scan_discovered: true,
            ..Default::default()
        });
    let (status, dry_run) = call(
        &ann,
        "/api/v3/settings/library-management/activation-previews",
        json!({
            "root_id": "music",
            "settings": proposed,
            "expected_settings_revision": revision,
            "expected_policy_revision": policy,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dry_run}");
    assert!(management_step(&library).await, "dry run planning runs");

    let management = Management::new(&library);
    let apply = format!("/api/v3/library/management/previews/{job}/apply");
    let apply_body = || {
        json!({
            "preview_token": preview["preview_token"],
            "expected_operation_row_revision":
                management.detail(&job).expect("detail").job.row_revision,
            "idempotency_key": "apply-1",
            "confirmation": true,
        })
    };
    let confirm = "/api/v3/settings/library-management/activation-confirmations";
    let confirm_body = json!({
        "settings": proposed,
        "proofs": [{
            "root_id": "music",
            "job_id": dry_run["job_id"],
            "preview_token": dry_run["preview_token"],
        }],
        "expected_settings_revision": revision,
        "confirmation": true,
    });

    let (status, body) = call(&bob, &apply, apply_body()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("PREVIEW_TOKEN_INVALID"));
    let (status, body) = call(&bob, confirm, confirm_body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("PREVIEW_TOKEN_INVALID"));

    clock.advance(20 * 60 * 1000);
    let (status, body) = call(&ann, &apply, apply_body()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&ann, confirm, confirm_body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A preview nobody applied loses its plan items a day after it expires,
/// and the files it generated go with the next publish tick unless
/// something else holds them. Its job, snapshot and History stay. Applied
/// runs, live previews, applies that began before the expiry (stopped or
/// not), previews less than a day past their expiry, previews with no
/// expiry, and a preview a live job was made from keep their items. A
/// dead duplicate resolution no longer holds "Undo match" back.
#[tokio::test]
async fn an_expired_preview_never_applied_loses_its_plan_a_day_later() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::jobs::models::{Control, OperationError};
    use droppedneedle_library::management::models::{ManagementError, SelectionKind};
    use droppedneedle_library::management::service::ApplyRequest;

    const DAY: i64 = 86_400_000;
    let clock = Arc::new(ManualClock::at(
        droppedneedle_kernel::clock::SystemClock.now_ms(),
    ));
    let managed = ManagedLibrary::start_on("lib-dead-previews", |_| {}, None, clock.clone()).await;
    let management = managed.management();
    let names = [
        "ready",
        "discarded",
        "applied",
        "begun",
        "stopped",
        "planning",
        "duplicate",
        "source",
        "live",
        "recent",
        "no-expiry",
    ];
    let mut albums = HashMap::new();
    for name in names {
        albums.insert(name, managed.add_album(name, 1).await);
    }
    let mut handles = HashMap::new();
    for name in names {
        let (handle, items) = managed
            .preview(SelectionKind::Albums, &[&albums[name].0], name)
            .await;
        assert!(!items.is_empty(), "{name} is planned");
        handles.insert(name, handle);
    }
    let job = |name: &str| handles[name].job_id.clone();
    let revision = |job: &str| management.detail(job).expect("detail").job.row_revision;
    let items = |job: &str| {
        management
            .items(job, -1, 100, &Default::default())
            .expect("items")
            .items
            .len()
    };

    management_apply(&managed.library, &handles["applied"]).await;
    let undo = management
        .undo_preview(
            &job("applied"),
            revision(&job("applied")),
            "undo-1",
            "admin",
        )
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    assert!(items(&undo.job_id) > 0);
    management
        .discard(&job("discarded"), revision(&job("discarded")))
        .expect("discarded");
    let db = managed.db();
    db.execute_batch(&format!(
        "UPDATE library_management_job_snapshots SET phase = 'planning' WHERE job_id = '{planning}'; \
         UPDATE library_operation_jobs SET state = 'stopped' WHERE id = '{planning}'; \
         UPDATE library_management_job_snapshots SET mode = 'duplicate_resolution' \
             WHERE job_id = '{duplicate}'; \
         UPDATE library_management_job_snapshots SET preview_expires_at = NULL \
             WHERE job_id = '{no_expiry}';",
        planning = job("planning"),
        duplicate = job("duplicate"),
        no_expiry = job("no-expiry"),
    ))
    .expect("previews seeded");
    // A job made from the source preview, as a duplicate resolution is,
    // still queued.
    let queued = management
        .create_preview(
            droppedneedle_library::management::service::PreviewRequest {
                selection: droppedneedle_library::management::models::Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![albums["source"].0.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(
                    droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID
                        .to_owned(),
                ),
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("queued".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("queued preview");
    db.execute(
        "UPDATE library_management_job_snapshots SET linked_operation_job_id = ?2 \
         WHERE job_id = ?1",
        [&queued.job_id, &job("source")],
    )
    .expect("linked to the source");
    // Two applies that began before the expiry; one is then stopped.
    let apply = |name: &str| {
        management
            .apply(
                &job(name),
                ApplyRequest {
                    preview_token: handles[name].preview_token.clone(),
                    expected_row_revision: revision(&job(name)),
                    idempotency_key: format!("apply-{name}"),
                    confirmation: true,
                    selection: None,
                },
                "admin",
            )
            .expect("apply queued")
    };
    apply("begun");
    apply("stopped");
    crate::common::library::operations(&managed.library)
        .control(
            &job("stopped"),
            Control::Stop,
            revision(&job("stopped")),
            None,
        )
        .expect("stopped while queued");

    // The duplicate preview's planned file was matched by hand before it.
    let hand_matched = albums["duplicate"].1[0].clone();
    db.execute_batch(&format!(
        "UPDATE local_track_external_identities SET decision_source = 'manual' \
             WHERE local_track_id = '{hand_matched}'; \
         INSERT INTO library_track_hand_matches (local_track_id, release_mbid, \
             release_track_mbid, matched_by_user_id, matched_at) \
             SELECT local_track_id, release_mbid, release_track_mbid, 'admin', 0 \
             FROM local_track_external_identities WHERE local_track_id = '{hand_matched}';"
    ))
    .expect("hand match seeded");
    let undo_match = || {
        let edition: i64 = db
            .query_row(
                "SELECT row_revision FROM local_album_external_identities \
                 WHERE local_album_id = ?1",
                [&albums["duplicate"].0],
                |row| row.get(0),
            )
            .expect("edition revision");
        crate::common::library::operations(&managed.library).unmatch_file(
            &albums["duplicate"].0,
            &hand_matched,
            edition,
            "admin",
        )
    };

    // Generated files: one only the ready preview holds, one an applied
    // run's undo holds too.
    let (own, shared) = ("a".repeat(64), "b".repeat(64));
    db.execute_batch(&format!(
        "INSERT INTO library_publish_blobs (sha256, bytes) VALUES ('{own}', x'01'), ('{shared}', x'02'); \
         INSERT INTO library_publish_blob_refs (sha256, owner_kind, owner_id) VALUES \
             ('{own}', 'preview', '{ready}'), ('{shared}', 'preview', '{ready}'), \
             ('{shared}', 'operation', 'bundle-kept');",
        ready = job("ready"),
    ))
    .expect("blobs seeded");

    clock.advance(2 * DAY + 60_000);
    let now = clock.now_ms();
    db.execute_batch(&format!(
        "UPDATE library_management_job_snapshots SET preview_expires_at = {live} \
             WHERE job_id = '{live_job}'; \
         UPDATE library_management_job_snapshots SET preview_expires_at = {recent} \
             WHERE job_id = '{recent_job}';",
        live = now + DAY,
        live_job = job("live"),
        recent = now - DAY + 3_600_000,
        recent_job = job("recent"),
    ))
    .expect("expiries seeded");
    let dead = [
        job("ready"),
        job("discarded"),
        job("planning"),
        job("duplicate"),
        undo.job_id.clone(),
    ];
    let kept = [
        job("applied"),
        job("begun"),
        job("stopped"),
        job("source"),
        job("live"),
        job("recent"),
        job("no-expiry"),
    ];
    let before: HashMap<String, (usize, i64)> = dead
        .iter()
        .chain(&kept)
        .map(|job| (job.clone(), (items(job), revision(job))))
        .collect();
    assert!(before.values().all(|(count, _)| *count > 0));
    assert!(
        matches!(
            undo_match(),
            Err(OperationError::Conflict(reason)) if reason.code == "HAND_MATCH_WRITTEN"
        ),
        "the dead duplicate preview still counts as a write"
    );

    // A pass told to stop at once clears nothing; the next one does.
    let stopped = management.clear_dead_previews(&|| false).expect("pass");
    assert_eq!(stopped.items, 0);
    let cleared = management.clear_dead_previews(&|| true).expect("pass");
    assert_eq!(cleared.previews, dead.len());
    assert_eq!(
        cleared.items,
        dead.iter().map(|job| before[job].0).sum::<usize>()
    );
    managed
        .library
        .publishing
        .publish_tick()
        .expect("publish tick");

    for job in &dead {
        assert_eq!(items(job), 0, "{job} lost its plan");
        assert!(revision(job) > before[job].1, "{job} changed for its page");
        let detail = management.detail(job).expect("job and snapshot stay");
        assert!(detail.summary.item_count > 0, "{job} keeps its summary");
        assert!(detail.plan_cleared, "{job} says its plan was cleared");
    }
    for job in &kept {
        assert_eq!(items(job), before[job].0, "{job} keeps its plan");
        assert!(!management.detail(job).expect("detail").plan_cleared);
    }
    let history: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_management_job_snapshots",
            [],
            |row| row.get(0),
        )
        .expect("history counts");
    assert_eq!(history, i64::try_from(names.len() + 2).expect("count"));
    let blob = |sha: &str| -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM library_publish_blobs WHERE sha256 = ?1",
            [sha],
            |row| row.get(0),
        )
        .expect("blob counts")
    };
    let preview_refs: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_publish_blob_refs WHERE owner_id = ?1",
            [&job("ready")],
            |row| row.get(0),
        )
        .expect("refs count");
    assert_eq!(preview_refs, 0);
    assert_eq!((blob(&own), blob(&shared)), (0, 1));
    assert!(clear_nothing(&management));

    assert!(
        undo_match().is_ok(),
        "Undo match is allowed once it is cleared"
    );
    let refused = management.apply(
        &job("ready"),
        ApplyRequest {
            preview_token: handles["ready"].preview_token.clone(),
            expected_row_revision: revision(&job("ready")),
            idempotency_key: "apply-late".to_owned(),
            confirmation: true,
            selection: None,
        },
        "admin",
    );
    assert!(
        matches!(refused, Err(ManagementError::Conflict(_))),
        "{refused:?}"
    );

    // The applies that began before the expiry still write.
    while management_step(&managed.library).await {}
    crate::common::library::operations(&managed.library)
        .control(
            &job("stopped"),
            Control::Resume,
            revision(&job("stopped")),
            None,
        )
        .expect("resumed");
    while management_step(&managed.library).await {}
    for name in ["begun", "stopped"] {
        let detail = management.detail(&job(name)).expect("detail");
        assert_eq!(detail.job.state.as_str(), "succeeded", "{name}");
        assert!(detail.job.succeeded_count > 0, "{name} wrote its files");
    }
    // The applied run still plans its undo.
    let again = management
        .undo_preview(
            &job("applied"),
            revision(&job("applied")),
            "undo-2",
            "admin",
        )
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    assert!(items(&again.job_id) > 0);
}

/// An automatic preview that finishes planning after its expiry is never
/// applied: it writes nothing and records no file as managed, and its
/// album is queued again, so the next look makes a new run that writes it.
#[tokio::test]
async fn an_automatic_preview_planned_after_its_expiry_is_queued_again() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::test_support::ManualClock;

    let clock = Arc::new(ManualClock::at(
        droppedneedle_kernel::clock::SystemClock.now_ms(),
    ));
    let managed = ManagedLibrary::start_on("lib-late-automatic", |_| {}, None, clock.clone()).await;
    let (album, tracks) = managed.add_album("late", 1).await;
    managed.activate().await;
    let states = || {
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_track_management_state WHERE local_track_id = '{}'",
            tracks[0]
        ))
    };
    let before = states();
    managed
        .library
        .identification
        .queue_automatic_management(&album);
    assert!(automatic_next(&managed.library).await, "a run starts");
    assert_eq!(managed.queue_row(&album), None, "the run took the album");
    clock.advance(25 * 3_600_000);
    while management_step(&managed.library).await {}

    let runs = managed.automatic_runs();
    assert_eq!(runs.len(), 1);
    assert_ne!(runs[0].0, "succeeded", "{runs:?}");
    assert_eq!(states(), before, "no file is recorded as managed");
    assert!(
        managed.queue_row(&album).is_some(),
        "the album is queued again"
    );

    managed.worker_looks().await;
    let runs = managed.automatic_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].0, "succeeded", "{runs:?}");
}

/// A cleanup pass that finds nothing more to clear.
fn clear_nothing(management: &droppedneedle_library::management::service::Management) -> bool {
    management.clear_dead_previews(&|| true).expect("pass") == Default::default()
}

/// A management step whose read finds the database busy puts its job
/// back in the queue as it stood, not failed, and the next step plans it.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_database_leaves_a_management_job_runnable() {
    use droppedneedle_kernel::db::{DbConfig, DbError, open_runtime};
    use droppedneedle_library::management::models::{ManagementError, Selection, SelectionKind};
    use droppedneedle_library::management::service::{Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;

    let scratch = Scratch {
        dir: ScratchDir::new("lib-management-busy"),
        identify: Arc::new(FakeProviders::default()),
        enrichment: None,
    };
    crate::common::migrated_db(&scratch.join("app.db"));
    // One request reader and a short wait for it: while a read holds it,
    // the worker's reads answer busy at once.
    let mut config = DbConfig::new(
        &scratch.join("app.db"),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_read_wait(std::time::Duration::from_millis(100));
    config.readers = 1;
    let runtime = open_runtime(&config).await.expect("database opens");
    let settings_store = Arc::new(
        ConfigStore::scratch(
            &scratch,
            Crypto::from_key_bytes(&[7u8; 32]).expect("test key"),
        )
        .expect("config opens"),
    );
    let platform = crate::common::TestPlatform::on(runtime.db(), &scratch)
        .settings(settings_store)
        .build()
        .await;
    let library = library_asking(&platform, scratch.identify.clone());
    let music = scratch.join("music");
    plant(&music, "incoming/busy.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/busy.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    runtime
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
    let settings = library
        .settings
        .store()
        .save_blocking(lm::initial_settings())
        .expect("settings saved");
    let management = Management::new(&library);
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album],
                    catalog_filter: None,
                },
                profile_id: Some(lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID.to_owned()),
                expected_settings_revision: lm::settings_revision(&settings),
                expected_policy_revision: library.core.policy_revision().expect("policy revision"),
                idempotency_key: Some("preview-busy".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview queued");

    // The reader is held: the step claims the job, a write, and its first
    // read is busy.
    let (entered, inside) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let held = {
        let db = runtime.db().clone();
        std::thread::spawn(move || {
            db.read_blocking("test.held", |_| {
                entered.send(()).expect("test waits");
                release.recv().expect("test lets go");
                Ok::<_, DbError>(())
            })
        })
    };
    inside.recv().expect("reader held");
    let step = Management::new(&library);
    let outcome = tokio::task::spawn_blocking(move || step.run_next("test-worker"))
        .await
        .expect("worker joins");
    let_go.send(()).expect("reader lets go");
    held.join().expect("reader joins").expect("held read");

    let job = management.detail(&handle.job_id).expect("detail").job;
    assert_eq!(job.state.as_str(), "queued", "{outcome:?}");
    assert!(
        matches!(outcome, Err(ManagementError::Busy(_))),
        "{outcome:?}"
    );
    assert!(management_step(&library).await, "planning runs");
    let job = management.detail(&handle.job_id).expect("detail").job;
    assert_eq!(job.state.as_str(), "ready");
    runtime.shutdown().await;
}

/// Each library worker recovers its own jobs, with no other library loop
/// running: a management job whose worker died, its lease run out, is
/// requeued and finished by a management step alone; on its own loop, the
/// management and the repairs worker each requeue and run at their first
/// turn a job a stopped process left running, and start a job queued
/// later on the wakeup its queueing sent.
#[tokio::test(flavor = "multi_thread")]
async fn each_library_worker_recovers_and_wakes() {
    use droppedneedle_library::jobs::{MANAGEMENT_WAKEUP, REPAIRS_WAKEUP};
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::{Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::repairs::models::Purpose;

    let case = "management, lease run out";
    let (_scratch, library, music) = bare_library("lib-management-dead-worker").await;
    plant(&music, "incoming/dead.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/dead.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
    let settings = library
        .settings
        .store()
        .save_blocking(lm::initial_settings())
        .expect("settings saved");
    let management = Management::new(&library);
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album],
                    catalog_filter: None,
                },
                profile_id: Some(lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID.to_owned()),
                expected_settings_revision: lm::settings_revision(&settings),
                expected_policy_revision: library.core.policy_revision().expect("policy revision"),
                idempotency_key: Some("preview-dead-worker".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview queued");

    // A worker took the job and died: the row says running, under a
    // lease that ran out a minute ago.
    library
        .scan_store
        .db()
        .run_sql(&format!(
            "UPDATE library_operation_jobs SET state = 'running', lease_owner = 'gone', \
             lease_expires_at = unixepoch('now') - 60, heartbeat_at = unixepoch('now') - 120 \
             WHERE id = '{}'",
            handle.job_id
        ))
        .expect("job held by a dead worker");

    assert!(
        management_step(&library).await,
        "{case}: the job is taken again"
    );
    let job = management.detail(&handle.job_id).expect("detail").job;
    assert_eq!(job.state.as_str(), "ready", "{case}: planning finished");

    let case = "management loop";
    let scratch = Scratch {
        dir: ScratchDir::new("lib-management-loop"),
        identify: Arc::new(FakeProviders::default()),
        enrichment: None,
    };
    crate::common::migrated_db(&scratch.join("app.db"));
    let db = droppedneedle_kernel::db::Db::open_for_tests(&scratch.join("app.db"))
        .expect("database opens");
    let platform = crate::common::TestPlatform::on(&db, &scratch)
        .settings(Arc::new(
            ConfigStore::scratch(
                &scratch,
                Crypto::from_key_bytes(&[7u8; 32]).expect("test key"),
            )
            .expect("config opens"),
        ))
        .build()
        .await;
    let library = library_with(&platform, scratch.identify.clone(), None);
    let music = scratch.join("music");
    plant(&music, "incoming/loop.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/loop.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    db.run_sql(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('admin', 'Admin', 'admin', 0)",
    )
    .expect("admin row");
    let settings = library
        .settings
        .store()
        .save_blocking(lm::initial_settings())
        .expect("settings saved");
    let management = Management::new(&library);
    let preview = |key: &str| {
        management
            .create_preview(
                PreviewRequest {
                    selection: Selection {
                        kind: SelectionKind::Albums,
                        ids: vec![album.clone()],
                        catalog_filter: None,
                    },
                    profile_id: Some(lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID.to_owned()),
                    expected_settings_revision: lm::settings_revision(&settings),
                    expected_policy_revision: library
                        .core
                        .policy_revision()
                        .expect("policy revision"),
                    idempotency_key: Some(key.to_owned()),
                    target_root_id: None,
                    overrides: None,
                    include_organized: false,
                    fetch_online: true,
                    stale_rules_only: false,
                },
                "admin",
            )
            .expect("preview queued")
            .job_id
    };
    // Waits on the job's own state, woken by each commit; the bound only
    // stops a hang.
    let settled = |job_id: String| {
        let (management, mut commits) = (management.clone(), db.commits());
        async move {
            let wait = async {
                loop {
                    let job_id = job_id.clone();
                    let step = management.clone();
                    let state = tokio::task::spawn_blocking(move || {
                        step.detail(&job_id).expect("detail").job.state
                    })
                    .await
                    .expect("detail joins");
                    if state.as_str() == "ready" {
                        return;
                    }
                    commits.changed().await.expect("database open");
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(60), wait)
                .await
                .expect("the job reached ready");
        }
    };

    // A process held the job and stopped before its lease ran out.
    let interrupted = preview("preview-interrupted");
    db.run_sql(&format!(
        "UPDATE library_operation_jobs SET state = 'running', lease_owner = 'stopped', \
         lease_expires_at = unixepoch('now') + 600, heartbeat_at = unixepoch('now') \
         WHERE id = '{interrupted}'"
    ))
    .expect("job held by a stopped process");

    droppedneedle_library::management::start(
        droppedneedle_library::management::service::Management::new(&library),
        &platform.supervisor,
    )
    .expect("management loop starts");
    settled(interrupted).await;

    let woken_at = library.wakeups.revision(MANAGEMENT_WAKEUP);
    let queued = preview("preview-queued");
    assert_ne!(
        library.wakeups.revision(MANAGEMENT_WAKEUP),
        woken_at,
        "{case}: queueing the job woke the worker"
    );
    settled(queued).await;

    assert_eq!(
        platform.supervisor.running_names(),
        vec![
            droppedneedle_library::management::JOB_NAME.to_owned(),
            droppedneedle_library::management::PREVIEW_CLEANUP_JOB.to_owned(),
        ],
        "{case}"
    );
    platform
        .supervisor
        .shutdown(std::time::Duration::from_secs(5))
        .await;

    let case = "repairs loop";
    let scratch = Scratch {
        dir: ScratchDir::new("lib-repairs-loop"),
        identify: Arc::new(FakeProviders::default()),
        enrichment: None,
    };
    crate::common::migrated_db(&scratch.join("app.db"));
    let db = droppedneedle_kernel::db::Db::open_for_tests(&scratch.join("app.db"))
        .expect("database opens");
    let platform = crate::common::TestPlatform::on(&db, &scratch)
        .settings(Arc::new(
            ConfigStore::scratch(
                &scratch,
                Crypto::from_key_bytes(&[7u8; 32]).expect("test key"),
            )
            .expect("config opens"),
        ))
        .build()
        .await;
    let library = library_with(&platform, scratch.identify.clone(), None);
    let repairs = crate::common::library::services(&library).repairs;
    // A recheck of an empty library: its report is ready once it runs.
    let check = |key: &str| {
        repairs
            .create(
                Purpose::ExistingMatches,
                "admin",
                key,
                Vec::new(),
                None,
                "test-matcher".to_owned(),
            )
            .expect("check queued")
            .id
    };
    // Waits on the job's own state, woken by each commit; the bound only
    // stops a hang.
    let settled = |job_id: String| {
        let (db, mut commits) = (db.clone(), db.commits());
        async move {
            let wait = async {
                loop {
                    let state: String = db.one(
                        "SELECT state FROM library_operation_jobs WHERE id = ?1",
                        rusqlite::params![&job_id],
                    );
                    if state == "ready" {
                        return;
                    }
                    commits.changed().await.expect("database open");
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(60), wait)
                .await
                .expect("the report is ready");
        }
    };

    // A process held the job and stopped before its lease ran out.
    let interrupted = check("repair-interrupted");
    db.run_sql(&format!(
        "UPDATE library_operation_jobs SET state = 'running', lease_owner = 'stopped', \
         lease_expires_at = unixepoch('now') + 600, heartbeat_at = unixepoch('now') \
         WHERE id = '{interrupted}'"
    ))
    .expect("job held by a stopped process");

    droppedneedle_library::repairs::start(
        crate::common::library::repair_worker(&library),
        &platform.supervisor,
    )
    .expect("repairs loop starts");
    settled(interrupted).await;

    let woken_at = library.wakeups.revision(REPAIRS_WAKEUP);
    let queued = check("repair-queued");
    assert_ne!(
        library.wakeups.revision(REPAIRS_WAKEUP),
        woken_at,
        "{case}: queueing the job woke the worker"
    );
    settled(queued).await;

    assert_eq!(
        platform.supervisor.running_names(),
        vec![droppedneedle_library::repairs::JOB_NAME.to_owned()],
        "{case}"
    );
    platform
        .supervisor
        .shutdown(std::time::Duration::from_secs(5))
        .await;
}

/// Art a publish wrote shows once the publish asks for the sweep: the
/// scan loop looks at the album again without a scan, so the cover's
/// version moves before the folder watcher (off here) would notice. An
/// import asks for the sweep too, so the album it adds gets the art in
/// its files, here an embedded picture, without a scan.
#[tokio::test(flavor = "multi_thread")]
async fn the_scan_loop_sweeps_album_art_when_a_publish_asks() {
    use droppedneedle_kernel::runtime_config::sections::FilesystemWatcher;

    let scratch = Scratch {
        dir: ScratchDir::new("lib-sweep-on-publish"),
        identify: Arc::new(FakeProviders::default()),
        enrichment: None,
    };
    crate::common::migrated_db(&scratch.join("app.db"));
    let db = droppedneedle_kernel::db::Db::open_for_tests(&scratch.join("app.db"))
        .expect("database opens");
    let platform = crate::common::TestPlatform::on(&db, &scratch)
        .settings(Arc::new(
            ConfigStore::scratch(
                &scratch,
                Crypto::from_key_bytes(&[7u8; 32]).expect("test key"),
            )
            .expect("config opens"),
        ))
        .build()
        .await;
    let library = library_with(&platform, scratch.identify.clone(), None);
    library
        .settings
        .store()
        .save_blocking(FilesystemWatcher {
            enabled: false,
            ..FilesystemWatcher::default()
        })
        .expect("watcher off");
    let music = scratch.join("music");
    let track_path = plant(&music, "album/track.flac", "management_full.flac");
    let cover = track_path.with_file_name("cover.png");
    let png = |rgb: [u8; 3]| {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(8, 8, image::Rgb(rgb))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("png");
        bytes
    };
    std::fs::write(&cover, png([30, 30, 200])).unwrap();
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "album/track.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let art = |album: String| {
        let path = scratch.join("app.db");
        async move {
            tokio::task::spawn_blocking(move || {
                droppedneedle_kernel::db::open_connection(&path)
                    .expect("db")
                    .query_row(
                        "SELECT content_hash, version, source FROM local_album_artwork \
                         WHERE local_album_id = ?1",
                        [&album],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .ok()
            })
            .await
            .expect("read joins")
        }
    };
    // Waits on the recorded version, woken by each commit; the bound only
    // stops a hang.
    let until_version = |version: i64| {
        let album = album.clone();
        let art = &art;
        let mut commits = db.commits();
        async move {
            let wait = async {
                loop {
                    if let Some(found) =
                        art(album.clone()).await.filter(|(_, at, _)| *at == version)
                    {
                        return found.0;
                    }
                    commits.changed().await.expect("database open");
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(20), wait).await
        }
    };

    crate::common::library::services(&library)
        .start_loops(&platform.supervisor)
        .expect("library loops start");
    let first = until_version(1)
        .await
        .expect("the boot sweep records the cover");

    // A publish replaced the cover; no scan runs and the watcher is off.
    std::fs::write(&cover, png([200, 30, 30])).unwrap();
    library.core.sweep_soon();
    let second = until_version(2)
        .await
        .expect("the sweep the publish asked for records the new cover");
    assert_ne!(first, second, "the new cover is recorded");

    // An import asks for the same sweep, so the album it adds has its
    // embedded picture recorded without a scan.
    let imported = {
        use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

        let release = Release {
            id: "30000000-0000-4000-8000-000000000001".to_owned(),
            release_group_id: "30000000-0000-4000-8000-000000000002".to_owned(),
            title: "Picture Album".to_owned(),
            artists: vec![CreditedArtist {
                id: "30000000-0000-4000-8000-000000000003".to_owned(),
                name: "Picture Band".to_owned(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            }],
            tracks: vec![ReleaseTrack {
                id: "30000000-0000-4000-8000-000000000004".to_owned(),
                recording_id: "30000000-0000-4000-8000-000000000005".to_owned(),
                title: "Picture Song".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            }],
            ..Release::default()
        };
        let source = scratch
            .to_path_buf()
            .join("incoming/picture-album/management_full.flac");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
        std::fs::copy(fixtures_dir().join("management_full.flac"), &source)
            .expect("download planted");
        library
            .imports
            .import_download(&DownloadImport {
                task_id: "task-picture".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release,
                files: vec![ImportSource {
                    path: source,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            })
            .expect("imported")
            .album_id
    };
    let mut commits = db.commits();
    let wait = async {
        loop {
            if let Some((_, _, source)) = art(imported.clone()).await {
                return source;
            }
            commits.changed().await.expect("database open");
        }
    };
    let recorded = tokio::time::timeout(std::time::Duration::from_secs(20), wait)
        .await
        .expect("the sweep the import asked for records the album's art");
    assert_eq!(
        recorded, "embedded",
        "the album's art is its embedded picture"
    );

    platform
        .supervisor
        .shutdown(std::time::Duration::from_secs(5))
        .await;
}

/// A Library Management job end to end:
/// - an album whose edition is a best guess is left alone with its reason;
/// - once confirmed, picking one file still plans (and moves) the whole
///   album, and a rename that only changes letter case goes through;
/// - the Picard-style profile then retags and moves the album, its cover
///   and rip log travel with it, a wrong token is refused, and results
///   and history read back;
/// - an undo preview, applied, puts files and sidecars back with their
///   tags, and a second undo is refused.
#[tokio::test]
async fn library_management_preview_apply_undo() {
    use droppedneedle_kernel::runtime_config::sections::NamingScript;
    use droppedneedle_library::management::models::{ItemFilter, Selection, SelectionKind};
    use droppedneedle_library::management::service::{ApplyRequest, Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::save::{TagEdit, save_tags};
    use droppedneedle_library::tags::{TagField, read_fields};

    let (scratch, library, music) = bare_library("lib-management-jobs").await;
    let first = plant(
        &music,
        "incoming/management track.flac",
        "management_full.flac",
    );
    let second = plant(&music, "incoming/second.flac", "management_full.flac");
    save_tags(
        &second,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Second Song".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["3".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("second file retagged");
    std::fs::write(music.join("incoming/cover.jpg"), b"cover bytes").expect("cover");
    std::fs::write(music.join("incoming/rip.log"), b"rip log").expect("log");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/management track.flac")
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
    // A second profile names files after their title in place, so the
    // first file's rename only changes letter case.
    let mut settings = lm::initial_settings();
    settings.profiles.push(lm::picard_style_organizer_profile());
    settings.naming_scripts.push(NamingScript {
        id: "in-place".to_owned(),
        name: "In place".to_owned(),
        source: "incoming/{title}.{ext}".to_owned(),
        ..NamingScript::default()
    });
    let mut in_place = settings
        .profiles
        .iter()
        .find(|profile| profile.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard preset")
        .clone();
    in_place.id = "in-place".to_owned();
    in_place.name = "In place".to_owned();
    in_place.organization.naming_script_id = "in-place".to_owned();
    in_place.organization.multi_disc_naming_script_id = None;
    settings.profiles.push(in_place);
    let settings = library
        .settings
        .store()
        .save_blocking(settings)
        .expect("settings saved");

    let management = Management::new(&library);
    let request =
        |profile: &str, kind: SelectionKind, ids: Vec<String>, key: &str| PreviewRequest {
            selection: Selection {
                kind,
                ids,
                catalog_filter: None,
            },
            profile_id: Some(profile.to_owned()),
            expected_settings_revision: lm::settings_revision(&settings),
            expected_policy_revision: library.core.policy_revision().expect("policy revision"),
            idempotency_key: Some(key.to_owned()),
            target_root_id: None,
            overrides: None,
            include_organized: false,
            fetch_online: true,
            stale_rules_only: false,
        };

    // The tie was decided as a best guess: its files wait, and say why.
    let guessed = management
        .create_preview(
            request(
                lm::PICARD_ORGANIZER_PROFILE_ID,
                SelectionKind::Albums,
                vec![album.clone()],
                "preview-guess",
            ),
            "admin",
        )
        .expect("preview queued");
    assert!(management_step(&library).await, "planning runs");
    let page = management
        .items(&guessed.job_id, -1, 100, &ItemFilter::default())
        .expect("items page");
    let reason = page.items[0].facts.reason.clone().expect("a reason");
    assert_eq!(reason.code, "UNCONFIRMED_MATCH");
    assert!(!reason.action.is_empty());
    crate::common::library::operations(&library)
        .confirm_match(&album, shown_revision(&library, &album), "admin")
        .expect("match confirmed");

    // One picked file moves its whole album; the case-only rename is the
    // file itself, not a collision.
    let in_place_job = management_run(
        &library,
        request(
            "in-place",
            SelectionKind::Tracks,
            vec![track.clone()],
            "preview-in-place",
        ),
    )
    .await;
    let detail = management.detail(&in_place_job).expect("detail");
    assert_eq!(detail.summary.selected_item_count, Some(1));
    assert_eq!(detail.summary.item_count, 2, "the whole album is planned");
    assert!(music.join("incoming/Management Track.flac").exists());
    assert!(music.join("incoming/Second Song.flac").exists());
    assert!(!first.exists() && !second.exists());
    let renamed = music.join("incoming/Management Track.flac");
    let tagged = read_fields(track_file(&renamed)).expect("fields read");

    // The Picard-style profile moves the album; its sidecars come along.
    let handle = management
        .create_preview(
            request(
                lm::PICARD_ORGANIZER_PROFILE_ID,
                SelectionKind::Albums,
                vec![album.clone()],
                "preview-picard",
            ),
            "admin",
        )
        .expect("preview queued");
    assert!(management_step(&library).await, "planning runs");
    let detail = management.detail(&handle.job_id).expect("detail");
    assert!(detail.ready_for_confirmation, "{:?}", detail.stale_reasons);
    let page = management
        .items(&handle.job_id, -1, 100, &ItemFilter::default())
        .expect("items page");
    let item = page
        .items
        .iter()
        .find(|item| item.source_rel == "incoming/Management Track.flac")
        .expect("planned file");
    assert!(item.eligibility.writes(), "{:?}", item.facts.reason);
    let dest = item.dest_rel.clone().expect("destination planned");
    let dest_dir = std::path::Path::new(&dest)
        .parent()
        .expect("destination folder")
        .to_path_buf();
    assert_eq!(
        page.items
            .iter()
            .map(|item| item.diff.sidecars.len())
            .sum::<usize>(),
        2,
        "cover and log are planned"
    );
    let wrong = management.apply(
        &handle.job_id,
        ApplyRequest {
            preview_token: "not-the-token".to_owned(),
            expected_row_revision: detail.job.row_revision,
            idempotency_key: "apply-1".to_owned(),
            confirmation: true,
            selection: None,
        },
        "admin",
    );
    assert!(wrong.is_err());
    management
        .apply(
            &handle.job_id,
            ApplyRequest {
                preview_token: handle.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "apply-1".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");
    assert!(management_step(&library).await, "apply runs");
    let applied = management.detail(&handle.job_id).expect("detail");
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert!(!renamed.exists(), "the source moved");
    assert!(music.join(&dest).exists(), "the file sits at its new path");
    assert!(music.join(&dest_dir).join("cover.jpg").exists());
    assert!(music.join(&dest_dir).join("rip.log").exists());
    assert!(!music.join("incoming/cover.jpg").exists());
    let results = management
        .results(&handle.job_id, -1, 100, None, false)
        .expect("results");
    assert!(
        results
            .items
            .iter()
            .all(|item| item.work_state == ResultState::Succeeded)
    );
    assert!(applied.undo_available_count >= 1);

    // Undo puts files, tags and sidecars back; a second undo is refused.
    let undo = management
        .undo_preview(&handle.job_id, applied.job.row_revision, "undo-1", "admin")
        .expect("undo preview queued");
    assert!(management_step(&library).await, "undo planning runs");
    let undo_detail = management.detail(&undo.job_id).expect("undo detail");
    assert!(undo_detail.ready_for_confirmation);
    management
        .apply(
            &undo.job_id,
            ApplyRequest {
                preview_token: undo.preview_token.clone(),
                expected_row_revision: undo_detail.job.row_revision,
                idempotency_key: "undo-apply-1".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("undo queued");
    assert!(management_step(&library).await, "undo runs");
    let undone = management.detail(&undo.job_id).expect("detail");
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert_eq!(
        read_fields(track_file(&renamed)).expect("restored file reads"),
        tagged,
        "undo puts every tag back"
    );
    assert_eq!(
        std::fs::read(music.join("incoming/cover.jpg")).expect("cover back"),
        b"cover bytes"
    );
    assert!(music.join("incoming/rip.log").exists());
    let source = management.detail(&handle.job_id).expect("detail");
    assert!(
        management
            .undo_preview(&handle.job_id, source.job.row_revision, "undo-2", "admin")
            .is_err(),
        "an undone run cannot be undone twice"
    );
    let (history, _) = management
        .history(Default::default())
        .expect("history reads");
    assert_eq!(history.len(), 4);
}

/// Run repair turns until the job leaves `queued` and `running`.
/// `path` is the job's own address; the job is read from its list.
async fn settle_repair(app: &TestApp, headers: &[(&str, &str)], path: &str) -> Value {
    let (list, id) = path.rsplit_once('/').expect("job path");
    app.until("the repair job settles", || async {
        let (status, body) = app.call_through_busy("GET", list, headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let job = body["items"]
            .as_array()?
            .iter()
            .find(|job| job["id"] == json!(id))?
            .clone();
        (!matches!(job["state"].as_str(), Some("queued" | "running"))).then_some(job)
    })
    .await
}

#[tokio::test]
async fn library_journey_identity_repair_and_preparation() {
    let rig = Rig::start("lib-repairs").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-r/01.flac", "flac_full_01.flac");
    plant(&music, "album-r/02.flac", "flac_full_02.flac");
    rig.recall_tagged();
    let run_id = app.add_library_folder("music", &music).await;
    let run_path = format!("/api/v3/library/scan/runs/{run_id}");
    let track_id = {
        rig.scan_store
            .track_at("music", "album-r/01.flac")
            .unwrap()
            .expect("track indexed")
    };
    let album = track_album(app, &headers, &track_id).await;
    let release = tagged_release(&rig.identify_store, &album);
    let scripted = &rig.identify;
    rig.identified(&album, 1).await;

    // Scan diagnostics: a redacted download, never a full path.
    let (status, body) = app
        .call("GET", &format!("{run_path}/diagnostics"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["format"], json!("droppedneedle-library-diagnostic-v2"));
    assert!(!body.to_string().contains(&*music.to_string_lossy()));
    let (status, _) = app
        .call(
            "GET",
            "/api/v3/library/scan/runs/nope/diagnostics",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A recheck while the match holds: one album, valid, nothing to apply.
    let (_, body) = app
        .call(
            "GET",
            "/api/v3/library/identity-repairs/estimate",
            &headers,
            None,
        )
        .await;
    assert_eq!(body["identity_count"], json!(1), "{body}");
    let create = json!({"idempotency_key": "repair-1"});
    let (status, job) = app
        .call(
            "POST",
            "/api/v3/library/identity-repairs",
            &headers,
            Some(create.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    let (_, again) = app
        .call(
            "POST",
            "/api/v3/library/identity-repairs",
            &headers,
            Some(create),
        )
        .await;
    assert_eq!(again["id"], job["id"], "same key, same job");
    let job_path = format!(
        "/api/v3/library/identity-repairs/{}",
        job["id"].as_str().expect("id")
    );
    let ready = settle_repair(app, &headers, &job_path).await;
    assert_eq!(ready["state"], json!("ready"), "{ready}");
    assert_eq!(
        ready["repair_summary"]["counts_by_finding"]["valid"],
        json!(1)
    );
    let findings_path = format!("{job_path}/findings");
    let (_, findings) = app.call("GET", &findings_path, &headers, None).await;
    let item = &findings["items"][0];
    assert_eq!(item["reason_code"], json!("CURRENT_IDENTITY_PASSES"));
    assert!(item["reason"]["action"].is_string(), "{findings}");

    // MusicBrainz now lists other recordings on the release: no file fits
    // it any more, so the recheck offers to detach the match.
    let mut moved = release.clone();
    for (index, track) in moved.tracks.iter_mut().enumerate() {
        track.recording_id = format!("00000000-0000-4000-8000-00000000000{index}");
        track.title = format!("Something else {index}");
        track.length_ms = Some(999_000);
    }
    scripted.set_recall(RecallResult {
        releases: vec![moved],
        ..RecallResult::default()
    });
    let (_, job) = app
        .call(
            "POST",
            "/api/v3/library/identity-repairs",
            &headers,
            Some(json!({"idempotency_key": "repair-2"})),
        )
        .await;
    let job_path = format!(
        "/api/v3/library/identity-repairs/{}",
        job["id"].as_str().expect("id")
    );
    let ready = settle_repair(app, &headers, &job_path).await;
    assert_eq!(
        ready["repair_summary"]["estimated_apply_changes"],
        json!(1),
        "{ready}"
    );
    let apply = format!("{job_path}/apply");
    let revision = ready["row_revision"].clone();
    let unconfirmed = json!({"expected_row_revision": revision, "confirmation": false});
    let (status, _) = app.call("POST", &apply, &headers, Some(unconfirmed)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let stale = json!({"expected_row_revision": 0, "confirmation": true});
    let (status, _) = app.call("POST", &apply, &headers, Some(stale)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let confirmed = json!({"expected_row_revision": revision, "confirmation": true});
    let (status, body) = app.call("POST", &apply, &headers, Some(confirmed)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = settle_repair(app, &headers, &job_path).await;
    assert_eq!(done["state"], json!("succeeded"), "{done}");
    assert_eq!(done["succeeded_count"], json!(1));
    assert!(rig.identify_store.album_identity(&album).unwrap().is_none());
    let (_, findings) = app
        .call("GET", &format!("{job_path}/findings"), &headers, None)
        .await;
    assert_eq!(findings["items"][0]["apply_result"], json!("DETACHED"));

    // The detach is undone from the album, like an edition change.
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album}/edition/undo"),
            &headers,
            Some(json!({
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let restored = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("restored");
    assert_eq!(restored.release_mbid.as_deref(), Some(release.id.as_str()));

    // Preparation (service-level): the album has its exact release, so the
    // report is ready or offers to place the files. Dismissing it changes nothing.
    scripted.set_recall(RecallResult {
        releases: vec![release.clone()],
        ..RecallResult::default()
    });
    let repairs = app.state().library_services.repairs.clone();
    let repair_job_id = job_path.rsplit_once('/').expect("job id").1.to_owned();
    let (prep_id, finding) = prepare_identities(app, "prep-1").await;
    let wrong_purpose = tokio::task::spawn_blocking({
        let repairs = repairs.clone();
        move || {
            repairs.findings(
                &repair_job_id,
                droppedneedle_library::repairs::models::Purpose::ManagementReadiness,
                100,
                None,
                None,
            )
        }
    })
    .await
    .expect("findings join");
    assert!(wrong_purpose.is_err(), "a repair is not a preparation");
    assert!(
        matches!(
            finding.finding_code,
            droppedneedle_library::repairs::models::FindingCode::Ready
                | droppedneedle_library::repairs::models::FindingCode::MappingReady
        ),
        "{finding:?}"
    );
    let discarded = discard_preparation(app, &prep_id).await;
    assert_eq!(
        discarded.terminal_code.as_deref(),
        Some("IDENTITY_PREPARATION_DISCARDED")
    );
    let (prep_list, _) = tokio::task::spawn_blocking({
        let repairs = repairs.clone();
        move || {
            repairs.history(
                droppedneedle_library::repairs::models::Purpose::ManagementReadiness,
                5,
                None,
            )
        }
    })
    .await
    .expect("history join")
    .expect("history");
    assert_eq!(prep_list.len(), 1);

    // Automatic edition acceptance: with the profile switch on, an album
    // without an exact edition gets the one edition that clearly fits,
    // as an unconfirmed automatic match with its undo.
    {
        use droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile;
        let page = "/api/v3/settings/library-management";
        let (status, saved) = app.call("GET", page, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let mut settings = saved.clone();
        settings
            .as_object_mut()
            .expect("settings")
            .remove("settings_revision");
        let mut profile = LibraryManagementProfile {
            id: "7c0f2f52-3a41-4d0e-9c57-2b1f4c6a8e10".to_owned(),
            name: "Auto".to_owned(),
            ..LibraryManagementProfile::default()
        };
        profile.identity.automatic_edition_acceptance_enabled = true;
        settings["profiles"]
            .as_array_mut()
            .expect("profiles")
            .push(serde_json::to_value(profile).expect("profile serializes"));
        settings["default_profile_id"] = json!("7c0f2f52-3a41-4d0e-9c57-2b1f4c6a8e10");
        let (status, body) = app
            .call(
                "PUT",
                page,
                &headers,
                Some(json!({
                    "settings": settings,
                    "expected_settings_revision": saved["settings_revision"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        app.seed_with(
            "DELETE FROM local_track_external_identities WHERE local_track_id IN \
             (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
            [&album],
        )
        .await;
        app.seed_with(
            "DELETE FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
        )
        .await;
        app.seed_with(
            "INSERT OR REPLACE INTO library_album_match_state (local_album_id, state, \
             reason_code, candidates_json, updated_at) \
             VALUES (?1, 'unmatched', 'NO_CANDIDATE', '[]', 1.0)",
            [&album],
        )
        .await;
    }
    let match_state = || -> Option<String> {
        use rusqlite::OptionalExtension as _;
        droppedneedle_kernel::db::open_connection(&app.config.library_db_path)
            .expect("db opens")
            .query_row(
                "SELECT state || ':' || reason_code FROM library_album_match_state \
                 WHERE local_album_id = ?1",
                [&album],
                |row| row.get(0),
            )
            .optional()
            .expect("match state")
    };
    // An album a person took the match off is left alone: the report
    // still suggests the edition, held by the gate.
    let held_by_person = |item: &droppedneedle_library::repairs::models::FindingRow, why: &str| {
        assert_eq!(
            item.finding_code,
            droppedneedle_library::repairs::models::FindingCode::ExactReleaseSuggested,
            "{why}: {item:?}"
        );
        assert_eq!(
            item.payload
                .summary
                .as_ref()
                .and_then(|summary| summary.auto_gate.as_deref()),
            Some("PERSON_DECLINED"),
            "{why}"
        );
        assert!(
            rig.identify_store.album_identity(&album).unwrap().is_none(),
            "{why}: no edition is given"
        );
    };
    app.seed_with(
        "UPDATE library_album_match_state SET reason_code = 'DETACHED_BY_PERSON' \
         WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    let (detached_id, item) = prepare_identities(app, "prep-detached").await;
    held_by_person(&item, "detached");
    assert_eq!(
        match_state().as_deref(),
        Some("unmatched:DETACHED_BY_PERSON")
    );
    discard_preparation(app, &detached_id).await;
    app.seed_with(
        "UPDATE library_album_match_state SET reason_code = 'NO_CANDIDATE' \
         WHERE local_album_id = ?1",
        [&album],
    )
    .await;

    let (auto_id, item) = prepare_identities(app, "prep-auto").await;
    assert_eq!(
        item.apply_result,
        Some(droppedneedle_library::repairs::models::ApplyResult::EditionAutoAccepted),
        "{item:?}"
    );
    assert_eq!(
        item.payload
            .summary
            .as_ref()
            .and_then(|summary| summary.auto_gate.as_deref()),
        Some("AUTO_ACCEPT")
    );
    let accepted = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("accepted");
    assert_eq!(accepted.release_mbid.as_deref(), Some(release.id.as_str()));
    // A confident acceptance is applied as confirmed: no flag remains.
    assert_eq!(match_state(), None);
    let (expected_album_revision, expected_identity_revision) =
        item.automatic_undo.expect("automatic undo revisions");
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album}/undo-automatic-edition"),
            &headers,
            Some(json!({
                "expected_album_revision": expected_album_revision,
                "expected_identity_revision": expected_identity_revision,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(rig.identify_store.album_identity(&album).unwrap().is_none());
    // The undo leaves no match, so the album is marked undone.
    assert_eq!(
        match_state().as_deref(),
        Some("unmatched:AUTOMATIC_EDITION_UNDONE")
    );

    // The undo stays undone: the next preparation does not accept again.
    discard_preparation(app, &auto_id).await;
    let (_, item) = prepare_identities(app, "prep-after-undo").await;
    held_by_person(&item, "undone");
    assert_eq!(
        match_state().as_deref(),
        Some("unmatched:AUTOMATIC_EDITION_UNDONE")
    );
    rig.stop().await;
}

/// Wait for a preparation job to settle via the service.
async fn settle_preparation(
    app: &TestApp,
    job_id: &str,
) -> droppedneedle_library::jobs::OperationJob {
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::repairs::models::Purpose;
    let repairs = app.state().library_services.repairs.clone();
    let job_id = job_id.to_owned();
    app.until("the preparation job settles", || {
        let repairs = repairs.clone();
        let job_id = job_id.clone();
        async move {
            let (items, _) = tokio::task::spawn_blocking(move || {
                repairs.history(Purpose::ManagementReadiness, 50, None)
            })
            .await
            .expect("history join")
            .expect("history");
            let found = items
                .into_iter()
                .find(|item| item.detail.job.id == job_id)?;
            (!matches!(
                found.detail.job.state,
                OperationState::Queued | OperationState::Running
            ))
            .then_some(found.detail.job)
        }
    })
    .await
}

/// Run a Prepare identities report to ready via the service; its job id and
/// first finding.
async fn prepare_identities(
    app: &TestApp,
    key: &str,
) -> (String, droppedneedle_library::repairs::models::FindingRow) {
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::repairs::models::{MANAGEMENT_MAPPING_VERSION, Purpose};
    let owner: String = app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE role = 'admin'",
            [],
            |row| row.get(0),
        )
        .expect("owner");
    let repairs = app.state().library_services.repairs.clone();
    let key = key.to_owned();
    let job = tokio::task::spawn_blocking(move || {
        repairs.create(
            Purpose::ManagementReadiness,
            &owner,
            &key,
            Vec::new(),
            None,
            MANAGEMENT_MAPPING_VERSION.to_owned(),
        )
    })
    .await
    .expect("create join")
    .expect("preparation created");
    let ready = settle_preparation(app, &job.id).await;
    assert_eq!(ready.state, OperationState::Ready, "{ready:?}");
    let repairs = app.state().library_services.repairs.clone();
    let job_id = job.id.clone();
    let page = tokio::task::spawn_blocking(move || {
        repairs.findings(&job_id, Purpose::ManagementReadiness, 100, None, None)
    })
    .await
    .expect("findings join")
    .expect("findings");
    (job.id, page.items.into_iter().next().expect("finding"))
}

/// Dismiss a Prepare identities report via the service, so another can start.
async fn discard_preparation(
    app: &TestApp,
    job_id: &str,
) -> droppedneedle_library::jobs::OperationJob {
    let job = settle_preparation(app, job_id).await;
    let repairs = app.state().library_services.repairs.clone();
    let id = job.id.clone();
    let rev = job.row_revision;
    tokio::task::spawn_blocking(move || repairs.discard(&id, rev))
        .await
        .expect("discard join")
        .expect("preparation discarded")
}

/// Library Management tools end to end, every write through the
/// publisher:
/// - the tag editor shows a file's tags; a saved edit writes the file and
///   keeps the value, and its undo puts the tag back despite the kept
///   value it saved;
/// - a reset that changes no tag only drops the kept value;
/// - a baseline restore puts the file back to its original, and the
///   purge then drops the originals after a typed confirmation;
/// - the journal reports nothing needing attention;
/// - a dry run, confirmed, turns automatic management on: a queued album
///   is then managed without asking, and looked at again it is left
///   alone because it is already managed.
#[tokio::test]
async fn library_management_tools_journey() {
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationProof, ActivationRequest,
    };
    use droppedneedle_library::management::models::{Selection, SelectionKind, TagEditMode};
    use droppedneedle_library::management::restore::{PurgeRequest, RestoreRequest};
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::{TagField, read_fields};

    use droppedneedle_library::management::enrich::{Cover, LyricsFound};
    use droppedneedle_library::test_support::ScriptedEnrichment;
    let cover = {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("png");
        bytes
    };
    let synced = "[00:01.00]Plain words\n".to_owned();
    let (scratch, library, music) = bare_library_with(
        "lib-management-tools",
        Some(Arc::new(ScriptedEnrichment {
            listenbrainz: None,
            lyrics: Some(LyricsFound {
                plain: Some("Plain words".to_owned()),
                synced: Some(synced.clone()),
            }),
            cover: Some(Cover {
                bytes: cover.clone(),
                mime: "image/png".to_owned(),
            }),
            ..Default::default()
        })),
    )
    .await;
    let file = plant(&music, "incoming/tool track.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/tool track.flac")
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
    // No MusicBrainz credits are scripted here, so the profile writes none.
    let mut settings = lm::initial_settings();
    settings.profiles.push(lm::picard_style_organizer_profile());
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
    // The settings page reads them first, which stores them normalized.
    lm::service::LibraryManagementService::new(Arc::new(library.settings.store().clone()))
        .get_settings()
        .expect("settings normalized");
    let original = read_fields(track_file(&file)).expect("original tags");
    let title = |path: &std::path::Path| {
        read_fields(track_file(path)).expect("tags read")[&TagField::Title].clone()
    };
    let management = Management::new(&library);
    let policy = library.core.policy_revision().expect("policy revision");
    let revision = || {
        lm::settings_revision(
            &library
                .settings
                .store()
                .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
                .expect("settings read"),
        )
    };
    let overrides = |_: &LibrarySetup| -> i64 {
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db opens")
            .query_row(
                "SELECT COUNT(*) FROM library_management_overrides",
                [],
                |row| row.get(0),
            )
            .expect("overrides counted")
    };

    // Art, lyrics, ReplayGain and a scrub land through the publisher and
    // all come off again with the run's undo.
    {
        use droppedneedle_kernel::runtime_config::sections::{LibraryManagement, ReplayGainMode};
        use droppedneedle_library::tags::save::read_document;
        let db = || {
            droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
                .expect("db")
        };
        droppedneedle_library::tags::save_tags(
            &file,
            &[droppedneedle_library::tags::TagEdit::native(
                "vorbis:SCRUB_ME",
                vec!["Calm".to_owned()],
            )],
        )
        .expect("custom tag planted");
        rescan(&library).await;
        let before = read_document(track_file(&file)).expect("tags before");
        let stored: LibraryManagement = library.settings.store().get().expect("settings");
        let mut enriched = stored.clone();
        for profile in enriched
            .profiles
            .iter_mut()
            .filter(|profile| profile.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.write_plain = true;
            profile.enrichment.lyrics.write_synced = true;
            profile.enrichment.replaygain.enabled = true;
            profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
            profile.enrichment.replaygain.album_aware = true;
            profile.artwork.embedded_enabled = true;
            profile.artwork.external_enabled = true;
            profile.metadata.scrub_unmanaged_tags = true;
        }
        library
            .settings
            .store()
            .save_blocking(enriched)
            .expect("profile saved");
        let normalize = || {
            lm::service::LibraryManagementService::new(Arc::new(library.settings.store().clone()))
                .get_settings()
                .expect("settings normalized");
        };
        normalize();
        let run = management
            .create_preview(
                droppedneedle_library::management::service::PreviewRequest {
                    selection: Selection {
                        kind: SelectionKind::Albums,
                        ids: vec![album.clone()],
                        catalog_filter: None,
                    },
                    profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                    expected_settings_revision: revision(),
                    expected_policy_revision: policy.clone(),
                    idempotency_key: Some("parity".to_owned()),
                    target_root_id: None,
                    overrides: None,
                    include_organized: false,
                    fetch_online: true,
                    stale_rules_only: false,
                },
                "admin",
            )
            .expect("parity preview");
        assert!(management_step(&library).await, "parity planning runs");
        let planned = management
            .items(&run.job_id, -1, 10, &Default::default())
            .expect("parity items")
            .items;
        let item = planned.first().expect("one file");
        assert!(item.eligibility.writes(), "{:?}", item.facts);
        assert!(
            item.diff
                .scrubbed_raw_tags
                .iter()
                .any(|tag| tag.key == "vorbis:SCRUB_ME"),
            "the preview lists the scrub"
        );
        let art = item
            .desired
            .artwork
            .iter()
            .find(|choice| choice.output_kind == "external_art")
            .expect("a cover file is planned");
        let (shown, mime) = management
            .preview_artwork(&run.job_id, item.ordinal, &art.blob_sha256)
            .expect("the preview serves its artwork");
        assert_eq!((shown, mime.as_str()), (cover.clone(), "image/png"));
        let applied = management_apply(&library, &run).await;
        assert_eq!(applied.job.state.as_str(), "succeeded");
        let rel: String = db()
            .query_row(
                "SELECT relative_path FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("managed path");
        let managed = music.join(&rel);
        let after = read_document(track_file(&managed)).expect("tags after");
        assert!(!after.native.contains_key("vorbis:SCRUB_ME"), "scrubbed");
        assert_eq!(
            after.values.get(&TagField::Lyrics),
            Some(&vec!["Plain words".to_owned()])
        );
        // The fixtures are digital silence: ReplayGain says so rather than
        // writing a made-up gain.
        assert!(
            item.facts
                .warnings
                .iter()
                .any(|warning| warning.contains("silent")),
            "{:?}",
            item.facts.warnings
        );
        assert!(!after.values.contains_key(&TagField::ReplayGainTrackGain));
        let front = after
            .pictures
            .iter()
            .find(|picture| picture.kind == 3)
            .expect("front cover embedded");
        assert!(image::load_from_memory(&front.data).is_ok());
        let lrc = managed.with_extension("lrc");
        assert_eq!(std::fs::read_to_string(&lrc).expect("lrc written"), synced);
        let cover_file = managed.parent().expect("album folder").join("cover.png");
        assert_eq!(std::fs::read(&cover_file).expect("cover written"), cover);

        let undo = management
            .undo_preview(
                &run.job_id,
                applied.job.row_revision,
                "undo-parity",
                "admin",
            )
            .expect("undo preview");
        assert!(management_step(&library).await, "undo planning runs");
        let undone = management_apply(&library, &undo).await;
        assert_eq!(undone.job.state.as_str(), "succeeded");
        let restored = read_document(track_file(&file)).expect("tags restored");
        assert_eq!(
            restored.native.get("vorbis:SCRUB_ME"),
            Some(&vec!["Calm".to_owned()]),
            "the scrubbed tag is back"
        );
        assert_eq!(restored.values, before.values, "every field as it was");
        assert_eq!(
            restored
                .pictures
                .iter()
                .map(|picture| &picture.data)
                .collect::<Vec<_>>(),
            before
                .pictures
                .iter()
                .map(|picture| &picture.data)
                .collect::<Vec<_>>(),
            "the pictures as they were"
        );
        assert!(!lrc.exists(), "the lyrics file is gone");
        assert!(!cover_file.exists(), "the cover file is gone");
        library
            .settings
            .store()
            .save_blocking(stored)
            .expect("profile back");
        normalize();
    }

    // The editor shows the file; a saved edit writes it and keeps it.
    let editor = management.tag_editor(&track).expect("tag editor");
    assert!(editor.accepted_identity, "{:?}", editor.identity_reason);
    assert!(
        editor
            .fields
            .iter()
            .any(|field| field.field_name == "title")
    );
    let edit = |mode: TagEditMode, value: &str, key: &str| TagEditRequest {
        local_track_id: track.clone(),
        mode,
        expected_settings_revision: revision(),
        expected_policy_revision: policy.clone(),
        fields: vec![("title".to_owned(), serde_json::json!(value))],
        idempotency_key: Some(key.to_owned()),
    };
    let saved = management
        .create_tag_edit(
            edit(TagEditMode::SaveOverride, "Edited Title", "edit-1"),
            "admin",
        )
        .expect("edit preview");
    assert!(management_step(&library).await, "edit planning runs");
    let applied = management_apply(&library, &saved).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert_eq!(title(&file), vec!["Edited Title".to_owned()]);
    assert_eq!(overrides(&library), 1, "the edit is kept");

    // Its undo is not blocked by the value the edit itself kept.
    let undo = management
        .undo_preview(
            &saved.job_id,
            applied.job.row_revision,
            "undo-edit",
            "admin",
        )
        .expect("undo preview");
    assert!(management_step(&library).await, "undo planning runs");
    let undone = management_apply(&library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert_eq!(title(&file), original[&TagField::Title]);
    assert_eq!(overrides(&library), 0, "the undo drops the kept value too");

    // Keeping the value the file already has writes nothing but keeps it;
    // a reset that changes no tag only drops it again.
    let current = original[&TagField::Title].join("; ");
    let keep = management
        .create_tag_edit(
            edit(TagEditMode::SaveOverride, &current, "edit-keep"),
            "admin",
        )
        .expect("keep preview");
    assert!(management_step(&library).await, "keep planning runs");
    let kept = management_apply(&library, &keep).await;
    assert_eq!(kept.job.terminal_code.as_deref(), Some("TAG_EDIT_SAVED"));
    assert_eq!(overrides(&library), 1, "the value is kept");
    let reset = management
        .create_tag_edit(edit(TagEditMode::ResetCanonical, "", "edit-reset"), "admin")
        .expect("reset preview");
    assert!(management_step(&library).await, "reset planning runs");
    let reset = management_apply(&library, &reset).await;
    assert_eq!(reset.job.state.as_str(), "succeeded");
    assert_eq!(overrides(&library), 0, "the kept value is gone");

    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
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
    fn refused_while_off<T: std::fmt::Debug>(
        result: Result<T, droppedneedle_library::management::models::ManagementError>,
    ) {
        match result {
            Err(droppedneedle_library::management::models::ManagementError::Conflict(message)) => {
                assert!(message.contains("switched off"), "{message}");
            }
            other => panic!("expected the library-off refusal, got {other:?}"),
        }
    }

    // Write once, then back to the original. The apply, queued before the
    // library is switched off, writes nothing while it is off and
    // finishes once it is back on.
    let once = management
        .create_tag_edit(edit(TagEditMode::WriteOnce, "Once", "edit-once"), "admin")
        .expect("write-once preview");
    assert!(management_step(&library).await, "write-once planning runs");
    let queued = management
        .apply(
            &once.job_id,
            droppedneedle_library::management::service::ApplyRequest {
                preview_token: once.preview_token.clone(),
                expected_row_revision: management
                    .detail(&once.job_id)
                    .expect("detail")
                    .job
                    .row_revision,
                idempotency_key: "apply-once".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");
    assert_eq!(queued.state.as_str(), "queued");
    switch(false);
    assert!(
        !management_step(&library).await,
        "a queued apply waits while the library is off"
    );
    assert_eq!(title(&file), original[&TagField::Title]);
    switch(true);
    while management_step(&library).await {}
    assert_eq!(
        management
            .detail(&once.job_id)
            .expect("detail")
            .job
            .state
            .as_str(),
        "succeeded"
    );
    assert_eq!(title(&file), vec!["Once".to_owned()]);
    let restore = management
        .create_restore_preview(
            RestoreRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album.clone()],
                    catalog_filter: None,
                },
                expected_settings_revision: revision(),
                expected_policy_revision: policy.clone(),
                idempotency_key: "restore-1".to_owned(),
            },
            "admin",
        )
        .expect("restore preview");
    assert!(management_step(&library).await, "restore planning runs");
    let restored = management_apply(&library, &restore).await;
    assert_eq!(restored.job.state.as_str(), "succeeded");
    assert_eq!(read_fields(track_file(&file)).expect("restored"), original);

    // The purge drops the originals only with the typed confirmation.
    let impact = management.purge_impact().expect("purge impact");
    assert_eq!(impact.baseline_count, 1);
    let purge = |phrase: &str, key: &str| PurgeRequest {
        impact_token: impact.impact_token.clone(),
        typed_confirmation: phrase.to_owned(),
        idempotency_key: key.to_owned(),
    };
    assert!(management.purge(purge("yes", "purge-0"), "admin").is_err());
    let purged = management
        .purge(purge("CONFIRM", "purge-1"), "admin")
        .expect("purged");
    assert_eq!(purged.purged_baseline_count, 1);
    assert_eq!(management.purge_impact().expect("impact").baseline_count, 0);
    assert_eq!(
        management
            .recovery_diagnostics()
            .expect("diagnostics")
            .needs_attention_count,
        0
    );

    // With the library switched off, a preview, an apply and an undo are
    // refused as a scan is (409 CONFLICT), and nothing is written.
    let album_preview = |key: &str| droppedneedle_library::management::service::PreviewRequest {
        selection: Selection {
            kind: SelectionKind::Albums,
            ids: vec![album.clone()],
            catalog_filter: None,
        },
        profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
        expected_settings_revision: revision(),
        expected_policy_revision: policy.clone(),
        idempotency_key: Some(key.to_owned()),
        target_root_id: None,
        overrides: None,
        include_organized: false,
        fetch_online: true,
        stale_rules_only: false,
    };
    let ready = management
        .create_preview(album_preview("before-off"), "admin")
        .expect("preview while on");
    assert!(management_step(&library).await, "planning runs");
    let ready_revision = management
        .detail(&ready.job_id)
        .expect("detail")
        .job
        .row_revision;
    switch(false);
    refused_while_off(management.create_preview(album_preview("while-off"), "admin"));
    refused_while_off(management.apply(
        &ready.job_id,
        droppedneedle_library::management::service::ApplyRequest {
            preview_token: ready.preview_token.clone(),
            expected_row_revision: ready_revision,
            idempotency_key: "apply-while-off".to_owned(),
            confirmation: true,
            selection: None,
        },
        "admin",
    ));
    let once_revision = management
        .detail(&once.job_id)
        .expect("detail")
        .job
        .row_revision;
    refused_while_off(management.undo_preview(
        &once.job_id,
        once_revision,
        "undo-while-off",
        "admin",
    ));
    assert!(!management_step(&library).await, "nothing was queued");
    assert_eq!(
        management
            .detail(&ready.job_id)
            .expect("detail")
            .job
            .state
            .as_str(),
        "ready"
    );
    assert_eq!(read_fields(track_file(&file)).expect("tags"), original);
    switch(true);
    management
        .discard(&ready.job_id, ready_revision)
        .expect("preview discarded");

    // A confirmed dry run turns automatic management on for the folder.
    let mut proposed = library
        .settings
        .store()
        .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
        .expect("settings read");
    let assignment = proposed
        .root_assignments
        .iter_mut()
        .find(|assignment| assignment.root_id == "music");
    match assignment {
        Some(assignment) => {
            assignment.enabled = true;
            assignment.automatic_scan_discovered = true;
        }
        None => proposed.root_assignments.push(
            droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment {
                root_id: "music".to_owned(),
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                enabled: true,
                automatic_scan_discovered: true,
                ..Default::default()
            },
        ),
    }
    let dry_run = management
        .create_activation(
            ActivationRequest {
                root_id: "music".to_owned(),
                settings: proposed.clone(),
                expected_settings_revision: revision(),
                expected_policy_revision: policy.clone(),
                idempotency_key: Some("dry-run".to_owned()),
            },
            "admin",
        )
        .expect("dry run");
    assert!(management_step(&library).await, "dry run planning runs");
    assert!(
        management
            .activation_detail(&dry_run.job_id)
            .expect("dry run detail")
            .ready_for_confirmation
    );
    // A dry run proves settings; it is never applied.
    assert!(management.reissue(&dry_run.job_id, "admin").is_err());
    let refused = management.apply(
        &dry_run.job_id,
        droppedneedle_library::management::service::ApplyRequest {
            preview_token: dry_run.preview_token.clone(),
            expected_row_revision: management
                .detail(&dry_run.job_id)
                .expect("detail")
                .job
                .row_revision,
            idempotency_key: "apply-dry-run".to_owned(),
            confirmation: true,
            selection: None,
        },
        "admin",
    );
    assert!(refused.is_err(), "an activation preview cannot be applied");
    management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: vec![ActivationProof {
                    root_id: "music".to_owned(),
                    job_id: dry_run.job_id.clone(),
                    preview_token: dry_run.preview_token.clone(),
                }],
                preflight_proofs: Vec::new(),
                expected_settings_revision: revision(),
                confirmation: true,
                organize_existing: false,
            },
            "admin",
        )
        .expect("activation confirmed");
    let proved = management.detail(&dry_run.job_id).expect("detail").job;
    assert_eq!(
        (proved.state.as_str(), proved.terminal_code.as_deref()),
        ("succeeded", Some("ACTIVATION_CONFIRMED")),
        "a confirmed dry run is done"
    );

    // While the library is switched off the worker plans nothing; the
    // album waits and is managed on the first look after it is back on.
    switch(false);
    library.identification.queue_automatic_management(&album);
    assert!(!automatic_next(&library).await, "no look while off");
    assert!(!management_step(&library).await, "nothing was planned");
    switch(true);

    // The album is then managed without asking: moved by the profile.
    library.identification.queue_automatic_management(&album);
    assert!(automatic_next(&library).await);
    assert!(management_step(&library).await, "automatic planning runs");
    assert!(management_step(&library).await, "automatic apply runs");
    assert!(!file.exists(), "the profile moved the file");
    let (history, _) = management.history(Default::default()).expect("history");
    let automatic = history
        .iter()
        .find(|item| item.origin == "scan_discovered")
        .expect("an automatic run");
    assert_eq!(automatic.mode, "automatic_apply");
    assert_eq!(automatic.job.state.as_str(), "succeeded");

    // Looked at again, the album is already managed: nothing new runs.
    library.identification.queue_automatic_management(&album);
    assert!(automatic_next(&library).await);
    let (again, _) = management.history(Default::default()).expect("history");
    assert_eq!(again.len(), history.len());

    // A new match revision (a new edition) is managed again.
    let db = || {
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db")
    };
    db().execute(
        "UPDATE local_album_external_identities SET row_revision = row_revision + 1 \
         WHERE local_album_id = ?1",
        [&album],
    )
    .expect("identity bumped");
    library.identification.queue_automatic_management(&album);
    assert!(automatic_next(&library).await);
    let (renewed, _) = management.history(Default::default()).expect("history");
    assert_eq!(
        renewed.len(),
        history.len() + 1,
        "a new edition is managed again"
    );
    assert!(management_step(&library).await, "re-planning runs");
    management_step(&library).await;

    // A second copy lands where the managed file sits: the clash is
    // settled by replacing the file in the way through the publisher: it
    // is set aside under the journal and recycled after the commit.
    let managed_rel: String = db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("managed track path");
    let second = plant(&music, "second/tool track.flac", "management_full.flac");
    rescan(&library).await;
    let second_track = library
        .scan_store
        .track_at("music", "second/tool track.flac")
        .unwrap()
        .expect("second copy indexed");
    let second_album = library
        .scan_store
        .album_for_track(&second_track)
        .unwrap()
        .expect("second album");
    scratch
        .identify
        .set_recall(ambiguous_recall(&library.identify_store, &second_album));
    library.identification.identify_tick().await;
    crate::common::library::operations(&library)
        .confirm_match(
            &second_album,
            shown_revision(&library, &second_album),
            "admin",
        )
        .expect("second match confirmed");
    let settings_now = revision();
    let clash = management
        .create_preview(
            droppedneedle_library::management::service::PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![second_album.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: settings_now.clone(),
                expected_policy_revision: policy.clone(),
                idempotency_key: Some("clash".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("clash preview");
    assert!(management_step(&library).await, "clash planning runs");
    let blocked = management
        .items(&clash.job_id, -1, 10, &Default::default())
        .expect("clash items")
        .items
        .into_iter()
        .find(|item| {
            item.eligibility == droppedneedle_library::management::models::Eligibility::Blocked
        })
        .expect("the copy is blocked by the clash");
    let source = management.detail(&clash.job_id).expect("clash detail");
    let replace_request = |key: &str| {
        droppedneedle_library::management::duplicates::DuplicateRequest {
        intent: droppedneedle_library::management::models::DuplicateIntent {
            source_job_id: clash.job_id.clone(),
            source_plan_item_ordinal: blocked.ordinal,
            collision_kind: droppedneedle_library::management::models::CollisionKind::SamePathDifferentContent,
            existing_root_id: "music".to_owned(),
            existing_relative_path: managed_rel.clone(),
            existing_local_track_id: None,
            action: droppedneedle_library::management::models::DuplicateAction::RecycleExistingKeepIncoming,
            alternate_relative_path: None,
        },
        expected_source_row_revision: source.job.row_revision,
        expected_settings_revision: settings_now.clone(),
        expected_policy_revision: policy.clone(),
        idempotency_key: key.to_owned(),
    }
    };
    let apply_request = |handle: &droppedneedle_library::management::models::PreviewHandle| {
        droppedneedle_library::management::service::ApplyRequest {
            preview_token: handle.preview_token.clone(),
            expected_row_revision: management
                .detail(&handle.job_id)
                .expect("detail")
                .job
                .row_revision,
            idempotency_key: format!("apply-{}", handle.job_id),
            confirmation: true,
            selection: None,
        }
    };
    let stop = |job_id: &str| {
        crate::common::library::operations(&library)
            .control(
                job_id,
                droppedneedle_library::jobs::models::Control::Stop,
                management.detail(job_id).expect("detail").job.row_revision,
                None,
            )
            .expect("stopped while queued")
    };
    let resolve = management
        .create_duplicate_preview(replace_request("resolve-clash"), "admin")
        .expect("duplicate preview");
    assert!(management_step(&library).await, "duplicate planning runs");
    let before_apply = std::fs::read(music.join(&managed_rel)).expect("existing bytes");
    let planned = management
        .items(&resolve.job_id, -1, 10, &Default::default())
        .expect("resolve items")
        .items;
    assert!(
        planned.iter().any(|item| item
            .facts
            .warnings
            .iter()
            .any(|warning| warning.contains(".recycle"))),
        "the preview names the recycle bin"
    );

    // A stop before the worker starts touches nothing.
    management
        .apply(&resolve.job_id, apply_request(&resolve), "admin")
        .expect("resolution queued");
    assert_eq!(stop(&resolve.job_id).state.as_str(), "stopped");
    management_step(&library).await;
    library.publishing.publish_tick().expect("maintenance runs");
    assert_eq!(
        std::fs::read(music.join(&managed_rel)).expect("bytes in place"),
        before_apply,
        "a stopped resolution leaves the file in the way where it was"
    );
    assert!(second.exists(), "the new copy stays where it was");
    assert!(walk_files(&music.join(".recycle")).is_empty());

    // The process dies right after the file in the way was set aside and
    // the new copy renamed into place, before the catalog commit. The
    // publish journal holds both files; the album waits for recovery.
    let resolve = management
        .create_duplicate_preview(replace_request("resolve-clash-again"), "admin")
        .expect("second duplicate preview");
    assert!(
        management_step(&library).await,
        "duplicate planning runs again"
    );
    library.publishing.arm_publish_crash(Some(
        droppedneedle_library::publish::CrashPoint::AfterFirstRename,
    ));
    management
        .apply(&resolve.job_id, apply_request(&resolve), "admin")
        .expect("resolution queued");
    management_step(&library).await;
    library.publishing.arm_publish_crash(None);
    assert_eq!(
        management
            .detail(&resolve.job_id)
            .expect("detail")
            .job
            .state
            .as_str(),
        "queued",
        "the album waits for recovery instead of failing"
    );
    assert!(
        walk_files(&music.join(".recycle")).is_empty(),
        "nothing reaches the recycle bin before the commit"
    );
    assert_eq!(
        walk_files(&music)
            .iter()
            .filter(|path| std::fs::read(path).ok().as_deref() == Some(before_apply.as_slice()))
            .count(),
        1,
        "the file in the way is kept, set aside"
    );
    // A stop while it waits does not strand it: the journal owns the
    // files, and recovery settles the publish either way.
    assert_eq!(stop(&resolve.job_id).state.as_str(), "stopped");
    library.publishing.publish_tick().expect("recovery runs");
    let holder: (String, String) = db()
        .query_row(
            "SELECT id, availability FROM local_tracks WHERE root_id = 'music' \
             AND relative_path = ?1",
            [&managed_rel],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the path is listed");
    assert_eq!(
        holder,
        (second_track.clone(), "indexed".to_owned()),
        "recovery finished the publish: the new copy holds the path"
    );
    assert!(!second.exists(), "the new copy moved into place");
    let recycled = walk_files(&music.join(".recycle"));
    let in_bin: Vec<&PathBuf> = recycled
        .iter()
        .filter(|path| std::fs::read(path).ok().as_deref() == Some(before_apply.as_slice()))
        .collect();
    assert_eq!(
        in_bin.len(),
        1,
        "the file in the way is in the recycle bin, once"
    );
    let named: String = db()
        .query_row(
            "SELECT recycle_to FROM library_publish_replacements WHERE recycled_at IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("the bin path is recorded");
    assert_eq!(
        PathBuf::from(&named),
        *in_bin[0],
        "the journal names the bin path"
    );
    let retired: (String, String) = db()
        .query_row(
            "SELECT availability, file_path FROM local_tracks WHERE id = ?1",
            [&track],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("replaced track kept");
    assert_eq!(retired, ("missing".to_owned(), named.clone()));
    assert!(
        management
            .detail(&resolve.job_id)
            .expect("detail")
            .undo_available_count
            > 0,
        "an album recovery finished after the stop can still be undone"
    );
}

/// A custom edition (files sealed under a release group, no release) is
/// managed from its manifest, writes no release ids, and waits once its
/// files no longer match what was sealed.
#[tokio::test]
async fn library_management_custom_edition_journey() {
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::{Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::{TagEdit, TagField, read_fields, save_tags};

    let (scratch, library, music) = bare_library("lib-management-custom").await;
    let file = plant(&music, "custom/sealed track.flac", "management_full.flac");
    let file2 = plant(&music, "custom/sealed track 2.flac", "management_full.flac");
    save_tags(
        &file2,
        &[
            TagEdit::new(TagField::Title, vec!["Second Track".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["2".to_owned()]),
            TagEdit::new(TagField::Genre, vec!["Jazz".to_owned()]),
            TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
        ],
    )
    .expect("second track tagged");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "custom/sealed track.flac")
        .unwrap()
        .expect("track indexed");
    let track2 = library
        .scan_store
        .track_at("music", "custom/sealed track 2.flac")
        .unwrap()
        .expect("second track indexed");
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
    let mut custom_settings = lm::initial_settings();
    custom_settings
        .profiles
        .push(lm::picard_style_organizer_profile());
    library
        .settings
        .store()
        .save_blocking(custom_settings)
        .expect("settings saved");
    lm::service::LibraryManagementService::new(Arc::new(library.settings.store().clone()))
        .get_settings()
        .expect("settings normalized");
    // Seal the album as a custom edition: its release is let go, and the
    // manifest records the files as they are.
    let db = || {
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db")
    };
    let release_id_before =
        read_fields(track_file(&file)).expect("tags")[&TagField::MusicBrainzReleaseId].clone();
    db().execute_batch(&format!(
        "UPDATE local_album_external_identities SET release_mbid = NULL, \
         row_revision = row_revision + 1 WHERE local_album_id = '{album}'; \
         UPDATE local_track_external_identities SET release_mbid = NULL, \
         release_track_mbid = NULL WHERE local_track_id IN ('{track}', '{track2}'); \
         INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
         release_group_mbid, album_title, album_artist_name, artist_mbid, album_metadata_json, \
         source_album_revision, input_revision, content_hash, sealed_by_user_id, sealed_at) \
         VALUES ('manifest-1', '{album}', 1, 'group-1', 'Sealed Album', 'Sealed Artist', NULL, \
         '{{\"year\": 2001, \"primary_genre\": \"Electronic; Ambient\"}}', 1, 'input', 'hash', 'admin', 0); \
         INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id, \
         source_track_revision, stat_revision, tag_revision, title, artist_name, album_title, \
         album_artist_name, disc_number, track_number, metadata_json) VALUES \
         ('manifest-1', 0, '{track}', 1, 's', 't', 'Sealed Title', 'Sealed Artist', 'Sealed Album', \
         'Sealed Artist', 1, 1, '{{\"genre\": \"Electronic; Ambient\"}}'), \
         ('manifest-1', 1, '{track2}', 1, 's2', 't2', 'Sealed Second', 'Sealed Artist', 'Sealed Album', \
         'Sealed Artist', 1, 2, '{{\"genre\": \"Jazz\"}}'); \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at) \
         VALUES ('{album}', 'manifest-1', 0);"
    ))
    .expect("custom edition sealed");
    let management = Management::new(&library);
    let revision = lm::settings_revision(
        &library
            .settings
            .store()
            .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
            .expect("settings read"),
    );
    // Verify the organizer's genre filter matches any track genre in
    // local_track_genres rather than the joined primary_genre scalar.
    let filter_preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Filter,
                    ids: Vec::new(),
                    catalog_filter: Some(
                        droppedneedle_library::management::models::CatalogFilter {
                            genre: Some("ambient".to_owned()),
                            ..Default::default()
                        },
                    ),
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: revision.clone(),
                expected_policy_revision: library.core.policy_revision().expect("policy revision"),
                idempotency_key: Some("custom-filter-genre".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("filter preview");
    assert!(management_step(&library).await, "filter planning runs");
    let filtered_items = management
        .items(&filter_preview.job_id, -1, 10, &Default::default())
        .expect("filtered items")
        .items;
    assert_eq!(
        filtered_items.len(),
        2,
        "organizer genre filter must find the album by its second track genre in local_track_genres"
    );
    // An accented genre query must fold via fold_text just like local_track_genres.folded_name.
    db().execute(
        "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
         VALUES (?1, 9, 'Électro', 'electro', 'local')",
        [&track],
    )
    .expect("seed accented genre");
    let accented_preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Filter,
                    ids: Vec::new(),
                    catalog_filter: Some(
                        droppedneedle_library::management::models::CatalogFilter {
                            genre: Some("Électro".to_owned()),
                            ..Default::default()
                        },
                    ),
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: revision.clone(),
                expected_policy_revision: library.core.policy_revision().expect("policy revision"),
                idempotency_key: Some("custom-filter-accented-genre".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("accented filter preview");
    assert!(management_step(&library).await, "accented filter runs");
    let accented_items = management
        .items(&accented_preview.job_id, -1, 10, &Default::default())
        .expect("accented filtered items")
        .items;
    assert_eq!(
        accented_items.len(),
        2,
        "organizer genre filter must fold accented queries like 'Électro' against folded_name"
    );
    let preview = |key: &str| PreviewRequest {
        selection: Selection {
            kind: SelectionKind::Albums,
            ids: vec![album.clone()],
            catalog_filter: None,
        },
        profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
        expected_settings_revision: revision.clone(),
        expected_policy_revision: library.core.policy_revision().expect("policy revision"),
        idempotency_key: Some(key.to_owned()),
        target_root_id: None,
        overrides: None,
        include_organized: false,
        fetch_online: true,
        stale_rules_only: false,
    };
    let handle = management
        .create_preview(preview("custom-1"), "admin")
        .expect("custom preview");
    assert!(management_step(&library).await, "custom planning runs");
    let applied = management_apply(&library, &handle).await;
    assert_eq!(
        applied.job.state.as_str(),
        "succeeded",
        "{:?}",
        applied.job.terminal_code
    );
    let rel: String = db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("managed path");
    let rel2: String = db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&track2],
            |row| row.get(0),
        )
        .expect("second managed path");
    let fields = read_fields(track_file(&music.join(&rel))).expect("managed tags");
    let fields2 = read_fields(track_file(&music.join(&rel2))).expect("second managed tags");
    assert_eq!(fields[&TagField::Title], vec!["Sealed Title".to_owned()]);
    assert_eq!(fields[&TagField::Album], vec!["Sealed Album".to_owned()]);
    assert_eq!(
        fields[&TagField::MusicBrainzReleaseId],
        release_id_before,
        "no release id is written for a custom edition"
    );
    assert_eq!(
        fields[&TagField::Genre],
        ["Electronic", "Ambient"],
        "first file keeps its own genres verbatim"
    );
    assert_eq!(
        fields2[&TagField::Genre],
        ["Jazz"],
        "second file keeps its own genre without pooling its neighbour's"
    );

    // A file added since the seal: the album waits for a new seal.
    plant(&music, "custom/added track.flac", "management_full.flac");
    rescan(&library).await;
    let extra = library
        .scan_store
        .track_at("music", "custom/added track.flac")
        .unwrap()
        .expect("added track indexed");
    db().execute(
        "UPDATE local_tracks SET local_album_id = ?1 WHERE id = ?2",
        [&album, &extra],
    )
    .expect("added to the album");
    let handle = management
        .create_preview(preview("custom-2"), "admin")
        .expect("second preview");
    assert!(management_step(&library).await, "second planning runs");
    let items = management
        .items(&handle.job_id, -1, 10, &Default::default())
        .expect("items")
        .items;
    assert!(
        items.iter().all(|item| item
            .reason()
            .is_some_and(|reason| reason.code == "RELEASE_NOT_SELECTED")),
        "a stale manifest blocks the album"
    );
}

/// Embedded art on an M4A file with a scrub on: the cover lands once and
/// a second run leaves the pictures alone (MP4 stores no picture types),
/// and the scrub keeps composer, work ids and ISRC while it removes an
/// unmanaged tag.
#[tokio::test]
async fn library_management_artwork_journey() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::{Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::save::read_document;
    use droppedneedle_library::tags::{TagEdit, TagField};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let cover = {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(8, 8, image::Rgb([30, 30, 200]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("png");
        bytes
    };
    let (scratch, library, music) = bare_library_with(
        "lib-management-artwork",
        Some(Arc::new(ScriptedEnrichment {
            listenbrainz: None,
            lyrics: None,
            cover: Some(Cover {
                bytes: cover,
                mime: "image/png".to_owned(),
            }),
            ..Default::default()
        })),
    )
    .await;
    let file = plant(&music, "art/cover track.m4a", "management_full.m4a");
    droppedneedle_library::tags::save_tags(
        &file,
        &[
            TagEdit::native("mp4:\u{a9}wrt", vec!["Ada Composer".to_owned()]),
            TagEdit::native(
                "mp4:----:MusicBrainz Work Id",
                vec!["c0ffee00-0000-4000-8000-00000000f001".to_owned()],
            ),
            TagEdit::native("mp4:----:MOOD", vec!["Calm".to_owned()]),
            TagEdit::new(TagField::Isrc, vec!["GBAYE0601498".to_owned()]),
        ],
    )
    .expect("tags planted");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "art/cover track.m4a")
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
    settings.profiles.push(lm::picard_style_organizer_profile());
    for profile in settings
        .profiles
        .iter_mut()
        .filter(|profile| profile.id == lm::PICARD_ORGANIZER_PROFILE_ID)
    {
        profile.artwork.embedded_enabled = true;
        profile.artwork.external_enabled = true;
        profile.metadata.scrub_unmanaged_tags = true;
    }
    library
        .settings
        .store()
        .save_blocking(settings)
        .expect("settings saved");
    let original = read_document(track_file(&file)).expect("original tags");
    lm::service::LibraryManagementService::new(Arc::new(library.settings.store().clone()))
        .get_settings()
        .expect("settings normalized");
    let db = || {
        droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
            .expect("db")
    };
    let management = Management::new(&library);
    let preview = |key: &str| PreviewRequest {
        selection: Selection {
            kind: SelectionKind::Albums,
            ids: vec![album.clone()],
            catalog_filter: None,
        },
        profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
        expected_settings_revision: lm::settings_revision(
            &library
                .settings
                .store()
                .get::<LibraryManagement>()
                .expect("settings read"),
        ),
        expected_policy_revision: library.core.policy_revision().expect("policy revision"),
        idempotency_key: Some(key.to_owned()),
        target_root_id: None,
        overrides: None,
        include_organized: false,
        fetch_online: true,
        stale_rules_only: false,
    };
    let managed_path = || {
        let rel: String = db()
            .query_row(
                "SELECT relative_path FROM local_tracks WHERE id = ?1",
                [&track],
                |row| row.get(0),
            )
            .expect("managed path");
        music.join(rel)
    };
    let managed_doc = || read_document(track_file(&managed_path())).expect("managed tags");

    let first = management
        .create_preview(preview("art-1"), "admin")
        .expect("first preview");
    assert!(management_step(&library).await, "first planning runs");
    let items = management
        .items(&first.job_id, -1, 10, &Default::default())
        .expect("items")
        .items;
    let item = items.first().expect("one file");
    assert!(item.eligibility.writes(), "{:?}", item.facts);
    assert!(item.diff.artwork_changed, "the cover is embedded");
    let scrubbed: Vec<&str> = item
        .diff
        .scrubbed_raw_tags
        .iter()
        .map(|tag| tag.key.as_str())
        .collect();
    assert!(scrubbed.contains(&"mp4:----:CUSTOM_KEEP"), "{scrubbed:?}");
    assert!(
        !scrubbed.contains(&"mp4:----:MOOD"),
        "mood is preserved by scrub: {scrubbed:?}"
    );
    assert!(
        scrubbed
            .iter()
            .all(|key| !key.contains("\u{a9}wrt") && !key.contains("MusicBrainz")),
        "composer and MusicBrainz ids are never scrubbed: {scrubbed:?}"
    );
    let applied = management_apply(&library, &first).await;
    assert_eq!(
        applied.job.state.as_str(),
        "succeeded",
        "{:?}",
        applied.job.terminal_code
    );
    let after = managed_doc();
    assert_eq!(after.pictures.len(), 1, "one cover, nothing piled up");
    assert_eq!(after.pictures[0].kind, 3);
    assert!(
        !after.native.contains_key("mp4:----:CUSTOM_KEEP"),
        "scrubbed"
    );
    assert!(after.native.contains_key("mp4:----:MOOD"), "mood kept");
    // Composer and work id are fields now: read back from the file's
    // own atoms, not listed as native items.
    assert_eq!(
        after.values.get(&TagField::Composer),
        Some(&vec!["Ada Composer".to_owned()]),
        "composer kept"
    );
    assert_eq!(
        after.values.get(&TagField::MusicBrainzWorkId),
        Some(&vec!["c0ffee00-0000-4000-8000-00000000f001".to_owned()]),
        "work id kept"
    );
    assert!(
        !after.native.contains_key("mp4:\u{a9}wrt"),
        "composer is a field, not a native item"
    );
    assert_eq!(
        after.values.get(&TagField::Isrc),
        Some(&vec!["GBAYE0601498".to_owned()]),
        "ISRC kept"
    );

    // Run it again: the cover is already there, so the pictures stay as
    // they are (no remove and re-embed, no second copy).
    let second = management
        .create_preview(preview("art-2"), "admin")
        .expect("second preview");
    assert!(management_step(&library).await, "second planning runs");
    let items = management
        .items(&second.job_id, -1, 10, &Default::default())
        .expect("items")
        .items;
    let item = items.first().expect("one file");
    assert!(
        !item.diff.artwork_changed,
        "{:?}",
        item.diff.field_mutations
    );
    assert!(
        item.diff
            .field_mutations
            .iter()
            .all(|mutation| mutation.name != "pictures"),
        "{:?}",
        item.diff.field_mutations
    );
    assert!(item.diff.scrubbed_raw_tags.is_empty());
    assert!(item.diff.generated.is_empty(), "the cover file is there");

    // Restoring the originals takes the generated cover file away too.
    let cover_file = managed_path()
        .parent()
        .expect("album folder")
        .join("cover.png");
    assert!(cover_file.exists(), "the cover file was written");
    let restore = management
        .create_restore_preview(
            droppedneedle_library::management::restore::RestoreRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album.clone()],
                    catalog_filter: None,
                },
                expected_settings_revision: lm::settings_revision(
                    &library
                        .settings
                        .store()
                        .get::<LibraryManagement>()
                        .expect("settings read"),
                ),
                expected_policy_revision: library.core.policy_revision().expect("policy revision"),
                idempotency_key: "art-restore".to_owned(),
            },
            "admin",
        )
        .expect("restore preview");
    assert!(management_step(&library).await, "restore planning runs");
    let restored = management_apply(&library, &restore).await;
    assert_eq!(
        restored.job.state.as_str(),
        "succeeded",
        "{:?}",
        restored.job.terminal_code
    );
    assert!(!cover_file.exists(), "the generated cover is gone");
    let back = read_document(track_file(&file)).expect("restored tags");
    assert_eq!(back.native, original.native, "the scrubbed tag is back");
    assert_eq!(
        back.pictures
            .iter()
            .map(|picture| &picture.data)
            .collect::<Vec<_>>(),
        original
            .pictures
            .iter()
            .map(|picture| &picture.data)
            .collect::<Vec<_>>(),
        "the pictures as they were"
    );
}

/// Management preview items include `local_artist_id` from `local_albums`
/// for both blocked and eligible items, and filtering by `artist_id` keeps
/// working alongside the join.
#[tokio::test]
async fn management_preview_items_include_local_artist_id() {
    use crate::common::auth::{test_principal, with_test_principal};
    use axum::body::Body;
    use axum::http::Request;
    use droppedneedle_auth::users::roles::{Role, SessionKind};
    use droppedneedle_library::management::settings as lm;
    use tower::ServiceExt as _;

    let (scratch, library, music) = bare_library("lib-mgmt-artist-links").await;
    plant(&music, "incoming/track.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "incoming/track.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let album_for_query = album.clone();
    let expected_artist_id: String = library
        .scan_store
        .db()
        .read("test.album_artist_id", move |conn| {
            conn.query_row(
                "SELECT album_artist_id FROM local_albums WHERE id = ?1",
                rusqlite::params![album_for_query],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .expect("album artist id");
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

    let shown = library
        .management_settings
        .get_settings()
        .expect("settings read");
    let revision = shown.settings_revision;
    let policy = library.core.policy_revision().expect("policy revision");
    let services = crate::common::library::services(&library);
    let app = with_test_principal(
        droppedneedle_library::http::management::routes()
            .with_state(services)
            .into_router(),
        test_principal("admin", Role::Admin, "sess-admin", SessionKind::Standard),
    );
    let call = |method: &'static str, uri: String, body: Option<Value>| {
        let mut builder = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let request = builder.body(body).expect("request builds");
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.expect("router answers");
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, json)
        }
    };

    // Blocked item (unconfirmed match) still exposes local_artist_id.
    let (status, blocked_preview) = call(
        "POST",
        "/api/v3/library/management/previews".to_owned(),
        Some(json!({
            "selection": {"kind": "albums", "ids": [album]},
            "profile_id": lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
            "expected_settings_revision": revision,
            "expected_policy_revision": policy,
            "idempotency_key": "blocked-artist-id",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{blocked_preview}");
    assert!(management_step(&library).await, "blocked planning runs");
    let blocked_job = blocked_preview["job_id"].as_str().expect("blocked job");
    let (status, blocked_page) = call(
        "GET",
        format!("/api/v3/library/management/previews/{blocked_job}/items"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{blocked_page}");
    let blocked_item = &blocked_page["items"][0];
    assert_eq!(
        blocked_item["eligibility"],
        json!("blocked"),
        "{blocked_page}"
    );
    assert_eq!(
        blocked_item["local_album_id"],
        json!(album),
        "{blocked_page}"
    );
    assert_eq!(
        blocked_item["local_artist_id"],
        json!(expected_artist_id),
        "{blocked_page}"
    );

    // Confirm the edition so the next preview plans an eligible item.
    crate::common::library::operations(&library)
        .confirm_match(&album, shown_revision(&library, &album), "admin")
        .expect("match confirmed");
    let (status, eligible_preview) = call(
        "POST",
        "/api/v3/library/management/previews".to_owned(),
        Some(json!({
            "selection": {"kind": "albums", "ids": [album]},
            "profile_id": lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
            "expected_settings_revision": revision,
            "expected_policy_revision": policy,
            "idempotency_key": "eligible-artist-id",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{eligible_preview}");
    assert!(management_step(&library).await, "eligible planning runs");
    let eligible_job = eligible_preview["job_id"].as_str().expect("eligible job");
    let (status, eligible_page) = call(
        "GET",
        format!("/api/v3/library/management/previews/{eligible_job}/items"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{eligible_page}");
    let eligible_item = &eligible_page["items"][0];
    assert!(
        matches!(
            eligible_item["eligibility"].as_str(),
            Some("eligible" | "warning")
        ),
        "{eligible_page}"
    );
    assert_eq!(
        eligible_item["local_album_id"],
        json!(album),
        "{eligible_page}"
    );
    assert_eq!(
        eligible_item["local_artist_id"],
        json!(expected_artist_id),
        "{eligible_page}"
    );

    // Filtering by artist_id works with the joined local_albums row.
    let (status, filtered) = call(
        "GET",
        format!(
            "/api/v3/library/management/previews/{eligible_job}/items?artist_id={expected_artist_id}"
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(
        filtered["items"].as_array().map(Vec::len),
        Some(1),
        "{filtered}"
    );
    let (status, empty) = call(
        "GET",
        format!(
            "/api/v3/library/management/previews/{eligible_job}/items?artist_id=missing-artist"
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["items"].as_array().map(Vec::len), Some(0), "{empty}");
}

/// An album waiting on an unsettled publish bundle never stalls independent
/// albums in the same job and never busy-spins: remaining unsettled work backs
/// off exponentially (`5s -> 15s -> 30s -> 60s`), and recovery settling any
/// bundle wakes the management worker immediately.
#[tokio::test(flavor = "multi_thread")]
async fn unsettled_bundle_backs_off_without_spinning() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::jobs::MANAGEMENT_WAKEUP;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::service::ApplyRequest;

    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let managed = ManagedLibrary::start_on(
        "lib-unsettled-backoff",
        |profile| {
            profile.genres.enabled = false;
        },
        None,
        clock.clone(),
    )
    .await;
    let (album_a, _) = managed.add_album("first", 1).await;
    let (album_b, _) = managed.add_album("second", 1).await;
    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album_a, &album_b], "backoff")
        .await;
    let management = managed.management();
    let detail = management.detail(&handle.job_id).expect("detail");
    assert!(detail.ready_for_confirmation, "{:?}", detail.stale_reasons);
    management
        .apply(
            &handle.job_id,
            ApplyRequest {
                preview_token: handle.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "apply-unsettled".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");

    // Pin an unsettled publish journal onto work item 0 referencing a root
    // that is not currently usable so recovery defers it.
    let stuck_staged = managed
        .music
        .join(".droppedneedle-management-stuck.tmp")
        .to_string_lossy()
        .into_owned();
    managed
        .db()
        .execute(
            "UPDATE library_operation_work SET bundle_id = 'stuck-bundle' \
             WHERE job_id = ?1 AND ordinal = 0",
            [&handle.job_id],
        )
        .expect("bundle pinned");
    managed
        .db()
        .execute(
            "INSERT INTO library_publish_journal \
             (id, bundle_id, kind, dest_root, dest_rel, staged, staged_sha256, state, seq) \
             VALUES ('j-stuck', 'stuck-bundle', 'audio', 'missing-root', 'stuck.flac', ?1, 'deadbeef', 'staged', 0)",
            [&stuck_staged],
        )
        .expect("unsettled journal inserted");

    // Step 1: ordinal 0 is unsettled, so ordinal 1 must still complete in this
    // pass instead of stalling behind ordinal 0; then the job backs off 5s.
    assert!(management_step(&managed.library).await, "first apply step");
    let after_first = management.detail(&handle.job_id).expect("detail").job;
    assert_eq!(after_first.state.as_str(), "queued");
    assert_eq!(
        after_first.succeeded_count, 1,
        "independent album 1 must not stall behind unsettled album 0"
    );

    let next_attempt = || -> Option<i64> {
        managed
            .db()
            .query_row(
                "SELECT next_attempt_at FROM library_operation_jobs WHERE id = ?1",
                [&handle.job_id],
                |row| row.get(0),
            )
            .expect("next_attempt_at")
    };
    let work_reason: Option<String> = managed
        .db()
        .query_row(
            "SELECT failure_code FROM library_operation_work WHERE job_id = ?1 AND ordinal = 0",
            [&handle.job_id],
            |row| row.get(0),
        )
        .expect("failure_code");
    assert_eq!(work_reason.as_deref(), Some("WAITING_ON_RECOVERY"));
    assert_eq!(next_attempt(), Some(clock.now_ms() + 5_000));

    // Must not busy-spin immediately or before the backoff expires.
    assert!(
        !management_step(&managed.library).await,
        "job must not re-claim immediately"
    );
    clock.advance(4_000);
    assert!(
        !management_step(&managed.library).await,
        "job must wait the full 5s backoff"
    );

    // Bounded exponential progression: 5s -> 15s -> 30s -> 60s -> 60s.
    for expected_ms in [15_000_i64, 30_000, 60_000, 60_000] {
        let due = next_attempt().expect("due timestamp");
        let delta = due - clock.now_ms();
        clock.advance(delta);
        assert!(management_step(&managed.library).await, "due retry step");
        assert_eq!(
            next_attempt(),
            Some(clock.now_ms() + expected_ms),
            "expected backoff {expected_ms}ms"
        );
        assert!(
            !management_step(&managed.library).await,
            "must stay deferred after backing off {expected_ms}ms"
        );
    }

    // Settling the bundle via recovery wakes management early (only 2s into
    // the 60s backoff) and lets ordinal 0 finish immediately.
    let mut wake_rx = managed.library.wakeups.subscribe(MANAGEMENT_WAKEUP);
    let _ = wake_rx.borrow_and_update();
    clock.advance(2_000);
    managed
        .db()
        .execute(
            "UPDATE library_publish_journal SET dest_root = 'music' WHERE id = 'j-stuck'",
            [],
        )
        .expect("root restored");
    let sandbox = droppedneedle_library::publish::Sandbox::new(vec![
        droppedneedle_library::publish::paths::Root::library("music", managed.music.clone()),
    ])
    .expect("sandbox");
    let recovered = droppedneedle_library::publish::reconcile(
        &managed.library.db,
        &sandbox,
        &managed.library.jobs,
        &*clock,
    )
    .expect("reconcile runs");
    assert!(
        recovered.iter().any(|item| item.bundle_id == "stuck-bundle"
            && item.action == droppedneedle_library::publish::RecoveryAction::Compensated),
        "recovery settled the bundle: {recovered:?}"
    );
    assert!(
        wake_rx.has_changed().unwrap_or(false),
        "recovery must wake library-management when a bundle settles"
    );

    assert!(
        management_step(&managed.library).await,
        "job claims immediately after recovery settles"
    );
    let done = management.detail(&handle.job_id).expect("detail").job;
    assert_eq!(done.state.as_str(), "succeeded");
    assert_eq!(done.succeeded_count, 2);
}

/// Stopping a Ready management preview discards it cleanly, and attempting
/// Resume on a stopped or discarded Ready preview returns 409 Conflict
/// (`PREVIEW_STOPPED`) and never queues or runs `apply_work` over disk files.
#[tokio::test(flavor = "multi_thread")]
async fn control_ready_stop_resume_never_runs_apply() {
    use droppedneedle_library::jobs::models::{Control, OperationError};
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-ready-stop-resume", |profile| {
        profile.genres.enabled = false;
    })
    .await;
    let (album, track_ids) = managed.add_album("alpha", 1).await;
    let orig_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&track_ids[0]],
            |row| row.get(0),
        )
        .expect("orig path");
    let orig_bytes = std::fs::read(managed.music.join(&orig_rel)).expect("orig bytes");

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "ready-stop")
        .await;
    assert!(
        items
            .iter()
            .any(|item| item.eligibility.writes() && item.diff.changes_anything()),
        "preview must plan a real write"
    );

    let management = managed.management();
    let ops = crate::common::library::operations(&managed.library);
    let detail = management.detail(&handle.job_id).expect("detail");
    assert_eq!(detail.job.state.as_str(), "ready");

    // Stop on a Ready preview must cancel/discard it cleanly.
    let stopped = ops
        .control(
            &handle.job_id,
            Control::Stop,
            detail.job.row_revision,
            Some("stop-ready-preview"),
        )
        .expect("stop ready preview");
    assert_eq!(
        stopped.state.as_str(),
        "cancelled",
        "stopping a Ready preview must cancel/discard it, not leave it resumable"
    );
    assert_eq!(stopped.terminal_code.as_deref(), Some("PREVIEW_STOPPED"));

    // Resume must return 409 Conflict with code PREVIEW_STOPPED.
    let resumed = ops.control(
        &handle.job_id,
        Control::Resume,
        stopped.row_revision,
        Some("resume-stopped-preview"),
    );
    match resumed {
        Err(OperationError::Conflict(reason)) => {
            assert_eq!(reason.code, "PREVIEW_STOPPED");
        }
        other => panic!("expected Conflict(PREVIEW_STOPPED), got {other:?}"),
    }

    // Worker must not claim or apply anything; file on disk stays untouched.
    assert!(!management_step(&managed.library).await);
    assert_eq!(
        std::fs::read(managed.music.join(&orig_rel)).expect("still on disk"),
        orig_bytes
    );

    // Even a legacy Stopped row whose snapshot is still in phase='ready'
    // must refuse Resume with PREVIEW_STOPPED and never run apply_work.
    let (handle2, _) = managed
        .preview(SelectionKind::Albums, &[&album], "ready-legacy-stop")
        .await;
    managed
        .db()
        .execute(
            "UPDATE library_operation_jobs SET state = 'stopped', terminal_code = 'STOPPED' \
             WHERE id = ?1",
            [&handle2.job_id],
        )
        .expect("force legacy stopped");
    let detail2 = management.detail(&handle2.job_id).expect("detail2");
    match ops.control(
        &handle2.job_id,
        Control::Resume,
        detail2.job.row_revision,
        Some("resume-legacy-stopped"),
    ) {
        Err(OperationError::Conflict(reason)) => {
            assert_eq!(reason.code, "PREVIEW_STOPPED");
        }
        other => panic!("expected Conflict(PREVIEW_STOPPED), got {other:?}"),
    }
    assert!(!management_step(&managed.library).await);
    assert_eq!(
        std::fs::read(managed.music.join(&orig_rel)).expect("still untouched"),
        orig_bytes
    );
}

/// An NFD sidecar at the destination collides with an NFC sidecar of the same
/// canonical name in both preview and apply (`CollisionGate`).
#[tokio::test(flavor = "multi_thread")]
async fn nfd_vs_nfc_sidecar_collision_caught_in_preview_and_apply() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};

    let managed = ManagedLibrary::start("lib-nfd-nfc-sidecar", |profile| {
        profile.genres.enabled = false;
        profile.organization.sidecar_patterns = vec!["*.cue".to_owned()];
    })
    .await;
    let (album, _) = managed.add_album("alpha", 1).await;

    // Discover the planned destination folder first.
    let (_, initial_items) = managed
        .preview(SelectionKind::Albums, &[&album], "find-dest")
        .await;
    let dest_rel = initial_items[0]
        .dest_rel
        .as_deref()
        .expect("planned destination");
    let dest_dir = Path::new(dest_rel).parent().expect("dest parent");
    std::fs::create_dir_all(managed.music.join(dest_dir)).expect("dest folder");

    // Source sidecar uses NFC; pre-existing destination sibling uses NFD.
    let nfc_name = "caf\u{00e9}.cue";
    let nfd_name = "cafe\u{0301}.cue";
    std::fs::write(managed.music.join("alpha").join(nfc_name), b"source cue").expect("source cue");
    std::fs::write(managed.music.join(dest_dir).join(nfd_name), b"dest cue").expect("dest cue");

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "nfd-nfc-check")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Blocked,
        "preview must block NFD-vs-NFC sidecar collision, got: {:?}",
        items[0]
    );
    assert_eq!(
        items[0].reason().map(|r| r.code.as_str()),
        Some("SIDECAR_COLLISION"),
        "{:?}",
        items[0].reason()
    );
}

/// Duplicate recycle (`RecycleIncomingKeepExisting`) blocks cleanly at preview
/// when no usable recycle bin exists (never falling back to generic text), and
/// when applied runs asynchronously through `apply_work` and a `publish/`
/// removal bundle rather than mutating the filesystem synchronously in HTTP.
#[tokio::test(flavor = "multi_thread")]
async fn duplicate_recycle_runs_through_publisher_job() {
    use droppedneedle_library::management::duplicates::DuplicateRequest;
    use droppedneedle_library::management::models::{
        CollisionKind, DuplicateAction, DuplicateIntent, Eligibility, SelectionKind,
    };
    use droppedneedle_library::management::service::ApplyRequest;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("lib-dup-recycle-publisher", |profile| {
        profile.genres.enabled = false;
    })
    .await;
    let (album, tracks) = managed.add_album("incoming-dup", 1).await;
    let incoming_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&tracks[0]],
            |row| row.get(0),
        )
        .expect("incoming rel");

    // Discover planned destination and plant a different file there to force a clash.
    let (_, probe_items) = managed
        .preview(SelectionKind::Albums, &[&album], "probe-dest")
        .await;
    let dest_rel = probe_items[0]
        .dest_rel
        .clone()
        .expect("planned destination");
    let dest_abs = managed.music.join(&dest_rel);
    std::fs::create_dir_all(dest_abs.parent().expect("parent")).expect("dest dir");
    std::fs::write(&dest_abs, b"existing-occupant-bytes").expect("occupant written");

    let (clash, clash_items) = managed
        .preview(SelectionKind::Albums, &[&album], "clash-preview")
        .await;
    let blocked = &clash_items[0];
    assert_eq!(blocked.eligibility, Eligibility::Blocked);
    let management = managed.management();
    let clash_detail = management.detail(&clash.job_id).expect("clash detail");

    // Part 1: make the recycle bin unusable (a regular file at `.recycle`)
    // and verify preview blocks both recycle actions cleanly with no fallback text.
    let bad_recycle = managed.music.join(".recycle");
    std::fs::write(&bad_recycle, b"not a folder").expect("blocker file at .recycle");
    for (tag, action) in [
        (
            "missing-bin-incoming",
            DuplicateAction::RecycleIncomingKeepExisting,
        ),
        (
            "missing-bin-existing",
            DuplicateAction::RecycleExistingKeepIncoming,
        ),
    ] {
        let handle = management
            .create_duplicate_preview(
                DuplicateRequest {
                    intent: DuplicateIntent {
                        source_job_id: clash.job_id.clone(),
                        source_plan_item_ordinal: blocked.ordinal,
                        collision_kind: CollisionKind::SamePathDifferentContent,
                        existing_root_id: "music".to_owned(),
                        existing_relative_path: dest_rel.clone(),
                        existing_local_track_id: None,
                        action,
                        alternate_relative_path: None,
                    },
                    expected_source_row_revision: clash_detail.job.row_revision,
                    expected_settings_revision: managed.settings_revision(),
                    expected_policy_revision: managed
                        .library
                        .core
                        .policy_revision()
                        .expect("policy"),
                    idempotency_key: tag.to_owned(),
                },
                "admin",
            )
            .expect("dup preview queued");
        assert!(management_step(&managed.library).await, "dup preview plans");
        let planned = management
            .items(&handle.job_id, -1, 10, &Default::default())
            .expect("items")
            .items;
        assert_eq!(planned.len(), 1);
        assert_eq!(
            planned[0].eligibility,
            Eligibility::Blocked,
            "{tag} must block when recycle bin is unusable: {:?}",
            planned[0]
        );
        assert!(
            !planned[0]
                .facts
                .warnings
                .iter()
                .any(|w| w.contains("the recycle bin")),
            "{tag} must not fall back to generic 'the recycle bin' text: {:?}",
            planned[0].facts.warnings
        );
    }

    // Part 2: restore a usable recycle bin, plan RecycleIncomingKeepExisting,
    // and confirm it runs asynchronously via apply_work + publish/ removal bundle.
    std::fs::remove_file(&bad_recycle).expect("remove blocker");
    let dup_handle = management
        .create_duplicate_preview(
            DuplicateRequest {
                intent: DuplicateIntent {
                    source_job_id: clash.job_id.clone(),
                    source_plan_item_ordinal: blocked.ordinal,
                    collision_kind: CollisionKind::SamePathDifferentContent,
                    existing_root_id: "music".to_owned(),
                    existing_relative_path: dest_rel.clone(),
                    existing_local_track_id: None,
                    action: DuplicateAction::RecycleIncomingKeepExisting,
                    alternate_relative_path: None,
                },
                expected_source_row_revision: clash_detail.job.row_revision,
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed.library.core.policy_revision().expect("policy"),
                idempotency_key: "dup-recycle-async".to_owned(),
            },
            "admin",
        )
        .expect("dup preview queued");
    assert!(management_step(&managed.library).await, "dup preview plans");
    let ready = management.detail(&dup_handle.job_id).expect("ready detail");
    assert!(ready.ready_for_confirmation, "{:?}", ready.stale_reasons);

    let applied_job = management
        .apply(
            &dup_handle.job_id,
            ApplyRequest {
                preview_token: dup_handle.preview_token.clone(),
                expected_row_revision: ready.job.row_revision,
                idempotency_key: "apply-dup-recycle".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");
    assert_eq!(
        applied_job.state.as_str(),
        "queued",
        "confirm/apply must queue work for the publisher worker, not mutate synchronously"
    );
    assert!(
        managed.music.join(&incoming_rel).exists(),
        "incoming file must not be removed synchronously during confirm()"
    );

    assert!(management_step(&managed.library).await, "apply worker runs");
    let finished = management.detail(&dup_handle.job_id).expect("finished");
    assert_eq!(finished.job.state.as_str(), "succeeded");
    assert!(!managed.music.join(&incoming_rel).exists());
    assert_eq!(
        std::fs::read(&dest_abs).expect("existing kept"),
        b"existing-occupant-bytes"
    );
    let bundle_id: Option<String> = managed
        .db()
        .query_row(
            "SELECT bundle_id FROM library_operation_work WHERE job_id = ?1 AND ordinal = 0",
            [&dup_handle.job_id],
            |row| row.get(0),
        )
        .expect("work bundle_id");
    let bundle_id = bundle_id.expect("removal must record publish bundle_id on work item");
    let journal_kind: String = managed
        .db()
        .query_row(
            "SELECT kind FROM library_publish_journal WHERE bundle_id = ?1 AND state = 'cleaned' LIMIT 1",
            [&bundle_id],
            |row| row.get(0),
        )
        .expect("cleaned removal journal row");
    assert_eq!(journal_kind, "remove");
    let _ = lm::PICARD_ORGANIZER_PROFILE_ID;
}

/// When `lyrics.required` is enabled and no lyrics exist (embedded, synced, or
/// on disk), planning an external cover (`cover.jpg`) must NOT satisfy the
/// lyrics requirement.
#[tokio::test(flavor = "multi_thread")]
async fn lyrics_required_blocks_even_when_external_cover_is_planned() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    // Minimal valid 1x1 PNG bytes for external cover generation.
    let mut png = Vec::new();
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode png");

    let enrichment = Arc::new(ScriptedEnrichment {
        cover: Some(droppedneedle_library::management::enrich::Cover {
            bytes: png,
            mime: "image/png".to_owned(),
        }),
        ..Default::default()
    });
    let managed = ManagedLibrary::scripted(
        "lib-lyrics-req-cover",
        |profile| {
            profile.genres.enabled = false;
            profile.artwork.external_enabled = true;
            profile.artwork.embedded_enabled = false;
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.required = true;
            profile.enrichment.lyrics.write_synced = true;
            profile.enrichment.lyrics.write_plain = false;
        },
        enrichment,
    )
    .await;
    let (album, _) = managed.add_album("alpha", 1).await;
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "lyrics-req")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Blocked,
        "missing required lyrics must block even when external cover.jpg is planned: {:?}",
        items[0]
    );
    assert_eq!(
        items[0].reason().map(|r| r.code.as_str()),
        Some("METADATA_UNAVAILABLE")
    );
}

/// When automatic management produces a blocked preview, it parks on
/// `PREVIEW_BLOCKED` instead of looping every preview expiry, and only
/// retries once album/match/file/profile state actually changes.
#[tokio::test(flavor = "multi_thread")]
async fn automatic_preview_blocked_parks_without_looping_on_expiry() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::management::models::SelectionKind;

    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let managed = ManagedLibrary::start_on(
        "lib-auto-blocked-park",
        |profile| {
            profile.genres.enabled = false;
            profile.organization.move_enabled = true;
            profile.organization.rename_enabled = true;
        },
        None,
        clock.clone(),
    )
    .await;
    let (album, _) = managed.add_album("alpha", 1).await;

    // Discover the planned destination and plant a colliding file so any
    // automatic preview for this album is blocked.
    let (_, probe) = managed
        .preview(SelectionKind::Albums, &[&album], "find-auto-dest")
        .await;
    let dest_rel = probe[0].dest_rel.clone().expect("dest");
    let dest_abs = managed.music.join(&dest_rel);
    std::fs::create_dir_all(dest_abs.parent().expect("parent")).expect("dir");
    std::fs::write(&dest_abs, b"blocking-file").expect("occupant");

    managed.activate().await;
    // Queue album and run automatic look + preview planning.
    managed.look(&album).await;
    let runs_before = managed.automatic_runs().len();
    assert_eq!(runs_before, 1, "first automatic preview started");

    // Re-queueing the unchanged album must park on PREVIEW_BLOCKED.
    managed
        .db()
        .execute(
            "INSERT OR REPLACE INTO library_management_automatic_queue \
             (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
             VALUES (?1, ?2, ?2, 0, NULL)",
            rusqlite::params![&album, clock.now_ms()],
        )
        .expect("requeue");
    clock.advance(60_000);
    assert!(
        automatic_next(&managed.library).await,
        "evaluates blocked preview"
    );
    let (not_before, reason): (i64, Option<String>) = managed
        .db()
        .query_row(
            "SELECT not_before_at, last_reason_code FROM library_management_automatic_queue \
             WHERE local_album_id = ?1",
            [&album],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("queue row");
    assert_eq!(reason.as_deref(), Some("PREVIEW_BLOCKED"));
    assert!(
        not_before > clock.now_ms() + 365 * 86_400_000,
        "PREVIEW_BLOCKED must be parked (not scheduled at preview expiry), got not_before={not_before}"
    );

    // Advancing well past the 24h preview expiry must NOT loop or create a
    // second automatic preview while nothing changed.
    clock.advance(48 * 3_600_000);
    assert!(
        !automatic_next(&managed.library).await,
        "parked PREVIEW_BLOCKED must not wake on preview expiry"
    );
    assert_eq!(managed.automatic_runs().len(), 1);

    // Even if re-queued manually while state is identical, it re-parks
    // instead of minting another blocked preview.
    managed
        .db()
        .execute(
            "UPDATE library_management_automatic_queue SET not_before_at = ?2 WHERE local_album_id = ?1",
            rusqlite::params![&album, clock.now_ms()],
        )
        .expect("force due");
    assert!(automatic_next(&managed.library).await);
    assert_eq!(
        managed.automatic_runs().len(),
        1,
        "identical fingerprint after expiry must still park instead of looping"
    );
}

/// An unconfirmed activation dry run (`create_activation`) previews proposed
/// settings and must NEVER write `library_track_management_state` rows to mark
/// albums organized.
#[tokio::test(flavor = "multi_thread")]
async fn unconfirmed_activation_dry_run_never_marks_albums_organized() {
    use droppedneedle_library::management::activation::ActivationRequest;
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-activation-dry-run-isolation", |profile| {
        profile.genres.enabled = false;
    })
    .await;
    managed.add_album("alpha", 1).await;
    // Organize the album once so its files match the profile exactly, then
    // wipe its management state rows.
    let (organize, _) = managed
        .preview(SelectionKind::Roots, &["music"], "organize-first")
        .await;
    management_apply(&managed.library, &organize).await;
    rescan(&managed.library).await;
    managed
        .db()
        .execute_batch(
            "DELETE FROM library_track_management_identity;
             DELETE FROM library_track_management_state;",
        )
        .expect("wipe management state");

    // Run an unconfirmed activation dry run for proposed settings.
    let mut proposed = managed
        .library
        .settings
        .store()
        .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
        .expect("settings read");
    match proposed
        .root_assignments
        .iter_mut()
        .find(|root| root.root_id == "music")
    {
        Some(root) => {
            root.enabled = true;
            root.automatic_scan_discovered = true;
        }
        None => proposed.root_assignments.push(
            droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment {
                root_id: "music".to_owned(),
                profile_id: Some(
                    droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID
                        .to_owned(),
                ),
                enabled: true,
                automatic_scan_discovered: true,
                ..Default::default()
            },
        ),
    }
    let management = managed.management();
    let dry_run = management
        .create_activation(
            ActivationRequest {
                root_id: "music".to_owned(),
                settings: proposed,
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed.library.core.policy_revision().expect("policy"),
                idempotency_key: Some("unconfirmed-dry-run".to_owned()),
            },
            "admin",
        )
        .expect("dry run queued");
    assert!(management_step(&managed.library).await, "dry run plans");
    let detail = management.detail(&dry_run.job_id).expect("detail");
    assert_eq!(detail.job.state.as_str(), "ready");

    let marked: i64 = managed
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_track_management_state",
            [],
            |row| row.get(0),
        )
        .expect("state count");
    assert_eq!(
        marked, 0,
        "unconfirmed activation dry run must never write library_track_management_state"
    );
}

/// Fixing a blocking profile setting via `save_settings` must wake albums
/// parked on `PREVIEW_BLOCKED` so automatic management completes without
/// manual intervention.
#[tokio::test(flavor = "multi_thread")]
async fn automatic_preview_blocked_wakes_on_settings_save() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::management::models::SelectionKind;

    let clock = Arc::new(ManualClock::at(1_720_000_000_000));
    let managed = ManagedLibrary::start_on(
        "lib-auto-blocked-wakes-on-save",
        |profile| {
            profile.genres.enabled = false;
            profile.organization.move_enabled = true;
            profile.organization.rename_enabled = true;
        },
        None,
        clock.clone(),
    )
    .await;
    let (album, _) = managed.add_album("alpha", 1).await;

    // Plant a colliding file at the planned destination so the automatic
    // preview is blocked and parks on PREVIEW_BLOCKED.
    let (_, probe) = managed
        .preview(SelectionKind::Albums, &[&album], "find-wake-dest")
        .await;
    let dest_rel = probe[0].dest_rel.clone().expect("dest");
    let dest_abs = managed.music.join(&dest_rel);
    std::fs::create_dir_all(dest_abs.parent().expect("parent")).expect("dir");
    std::fs::write(&dest_abs, b"blocking-file").expect("occupant");

    managed.activate().await;
    managed.look(&album).await;
    assert_eq!(managed.automatic_runs().len(), 1, "first blocked preview");

    // Re-queueing the unchanged album parks it on PREVIEW_BLOCKED.
    managed
        .db()
        .execute(
            "INSERT OR REPLACE INTO library_management_automatic_queue \
             (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
             VALUES (?1, ?2, ?2, 0, NULL)",
            rusqlite::params![&album, clock.now_ms()],
        )
        .expect("requeue");
    clock.advance(60_000);
    assert!(automatic_next(&managed.library).await);
    let reason: Option<String> = managed
        .db()
        .query_row(
            "SELECT last_reason_code FROM library_management_automatic_queue WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("parked reason");
    assert_eq!(reason.as_deref(), Some("PREVIEW_BLOCKED"));

    // Clear the blocker without rescanning: the album stays parked on
    // PREVIEW_BLOCKED until a settings save wakes it.
    std::fs::remove_file(&dest_abs).expect("remove occupant");
    clock.advance(60_000);
    assert!(
        !automatic_next(&managed.library).await,
        "album remains parked before save_settings"
    );

    // Save updated settings via save_settings; this must wake PREVIEW_BLOCKED.
    let mut updated: LibraryManagement = managed
        .library
        .settings
        .store()
        .get()
        .expect("read settings");
    updated.preview_retention_hours = 48;
    managed
        .library
        .management_settings
        .save_settings(updated, &managed.settings_revision())
        .expect("save_settings succeeds");

    // Advance past settle window; automatic management should immediately pick
    // up the woken album and complete it.
    clock.advance(60_000);
    assert!(
        automatic_next(&managed.library).await,
        "woken PREVIEW_BLOCKED album must run after save_settings"
    );
    assert!(
        management_step(&managed.library).await,
        "new automatic preview plans"
    );
    assert!(
        management_step(&managed.library).await,
        "unblocked automatic job applies and finishes"
    );
    let runs = managed.automatic_runs();
    assert_eq!(
        runs.len(),
        2,
        "second automatic run created after settings fix"
    );
    assert_eq!(runs[1].0, "succeeded");
}

/// Unmatched albums can be edited in the Tag Editor, previewed and organized by
/// hand from their local tags (with Undo succeeding cleanly and without
/// touching MusicBrainz IDs), skip automatic runs by default, and run
/// automatically when `unmatched_albums = LocalTags` once identification has
/// settled as unmatched.
#[tokio::test(flavor = "multi_thread")]
async fn unmatched_local_tags_preview_tag_editor_automatic_and_undo() {
    use droppedneedle_kernel::runtime_config::sections::UnmatchedAlbumsPolicy;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::management::models::{SelectionKind, TagEditMode};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::{TagField, read_fields};

    let clock = Arc::new(ManualClock::at(1_720_000_000_000));
    let managed = ManagedLibrary::start_on(
        "lib-local-tags",
        |profile| {
            profile.genres.enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = false;
            profile.organization.move_enabled = true;
            profile.organization.rename_enabled = true;
        },
        None,
        clock.clone(),
    )
    .await;

    // Plant an unmatched FLAC and scan it (no identification match).
    let rel = "unmatched-a/01.flac";
    let file = plant(&managed.music, rel, "flac_full_01.flac");
    rescan(&managed.library).await;
    let track = managed
        .library
        .scan_store
        .track_at("music", rel)
        .unwrap()
        .expect("track indexed");
    let album = managed
        .library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    // Settle identification as unmatched (empty recall -> no candidates).
    managed.scratch.identify.set_recall(RecallResult::default());
    assert_eq!(managed.library.identification.identify_tick().await, 1);

    let orig_fields = read_fields(track_file(&file)).expect("read original tags");
    let orig_title = orig_fields
        .get(&TagField::Title)
        .cloned()
        .unwrap_or_default();
    let orig_mb_release = orig_fields
        .get(&TagField::MusicBrainzReleaseId)
        .cloned()
        .unwrap_or_default();

    // 1. Tag Editor works on an unmatched album and reports `local_tags = true`.
    let management = managed.management();
    let editor = management.tag_editor(&track).expect("tag editor");
    assert!(editor.local_tags, "unmatched album edits via local tags");
    assert!(!editor.accepted_identity);
    let policy = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let edit_handle = management
        .create_tag_edit(
            TagEditRequest {
                local_track_id: track.clone(),
                mode: TagEditMode::WriteOnce,
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: policy.clone(),
                fields: vec![("title".to_owned(), json!("Local Edited Title"))],
                idempotency_key: Some("local-tag-edit".to_owned()),
            },
            "admin",
        )
        .expect("tag edit preview queued");
    assert!(management_step(&managed.library).await, "tag edit plans");
    let applied_edit = management_apply(&managed.library, &edit_handle).await;
    assert_eq!(
        applied_edit.job.state.as_str(),
        "succeeded",
        "tag edit apply failed: {:?} items={:?}",
        applied_edit.job,
        management
            .items(&edit_handle.job_id, -1, 10, &Default::default())
            .ok()
    );
    let after_edit = read_fields(track_file(&file)).expect("read after edit");
    assert_eq!(
        after_edit.get(&TagField::Title),
        Some(&vec!["Local Edited Title".to_owned()])
    );
    assert_eq!(
        after_edit
            .get(&TagField::MusicBrainzReleaseId)
            .cloned()
            .unwrap_or_default(),
        orig_mb_release,
        "local-tags edit must never alter MusicBrainz IDs"
    );

    // 2. Undo of the local-tags run succeeds cleanly without `IdentityChanged`.
    let undo_handle = management
        .undo_preview(
            &edit_handle.job_id,
            applied_edit.job.row_revision,
            "undo-local-edit",
            "admin",
        )
        .expect("undo preview queued");
    assert!(management_step(&managed.library).await, "undo plans");
    let undone = management_apply(&managed.library, &undo_handle).await;
    assert_eq!(
        undone.job.state.as_str(),
        "succeeded",
        "Undo of local-tags run must succeed: {:?}",
        undone.job
    );
    let after_undo = read_fields(track_file(&file)).expect("read after undo");
    assert_eq!(
        after_undo
            .get(&TagField::Title)
            .cloned()
            .unwrap_or_default(),
        orig_title
    );

    // 3. Manual preview + apply organizes the unmatched album from local tags,
    // marks it organized (no re-run loop), and invalidates if tags change or
    // if a real MusicBrainz match later lands.
    let (manual, items) = managed
        .preview(SelectionKind::Albums, &[&album], "manual-local-1")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].eligibility.as_str(), "eligible", "{items:?}");
    let applied_manual = management_apply(&managed.library, &manual).await;
    assert_eq!(applied_manual.job.state.as_str(), "succeeded");

    let (second, second_items) = managed
        .preview(SelectionKind::Roots, &["music"], "manual-local-2")
        .await;
    assert!(
        second_items.is_empty(),
        "already organized: {second_items:?}"
    );
    assert_eq!(
        management
            .detail(&second.job_id)
            .expect("detail")
            .summary
            .organized_album_count,
        1
    );

    // Undo the manual organize cleanly too.
    let undo_manual = management
        .undo_preview(
            &manual.job_id,
            applied_manual.job.row_revision,
            "undo-local-manual",
            "admin",
        )
        .expect("undo manual preview");
    assert!(management_step(&managed.library).await, "undo manual plans");
    let undone_manual = management_apply(&managed.library, &undo_manual).await;
    assert_eq!(undone_manual.job.state.as_str(), "succeeded");

    // 4. Automatic management: default `Skip` does not run on unmatched albums;
    // switching `unmatched_albums = LocalTags` runs automatically once settled.
    managed.activate().await;
    managed.look(&album).await;
    assert!(
        managed.automatic_runs().is_empty(),
        "default UnmatchedAlbumsPolicy::Skip must not auto-manage unmatched albums"
    );

    let (dry_run, proposed) = managed
        .dry_run("dry-run-local-tags", |settings| {
            for profile in settings
                .profiles
                .iter_mut()
                .filter(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
            {
                profile.identity.unmatched_albums = UnmatchedAlbumsPolicy::LocalTags;
            }
        })
        .await;
    management
        .confirm_activation(
            droppedneedle_library::management::activation::ActivationConfirm {
                settings: proposed,
                proofs: vec![
                    droppedneedle_library::management::activation::ActivationProof {
                        root_id: "music".to_owned(),
                        job_id: dry_run.job_id,
                        preview_token: dry_run.preview_token,
                    },
                ],
                preflight_proofs: Vec::new(),
                expected_settings_revision: managed.settings_revision(),
                confirmation: true,
                organize_existing: false,
            },
            "admin",
        )
        .expect("re-activation confirmed");
    managed.look(&album).await;
    let runs = managed.automatic_runs();
    assert_eq!(
        runs.len(),
        1,
        "LocalTags policy auto-manages settled unmatched album"
    );
    assert_eq!(runs[0].0, "succeeded");
}

/// Ordered `organization.path_rules` pick the first rule whose condition is
/// truthy and fall back to the multi-disc or standard naming script when none
/// match.
#[tokio::test(flavor = "multi_thread")]
async fn conditional_path_rules_pick_first_match_or_fallback() {
    use droppedneedle_kernel::runtime_config::sections::PathRule;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("lib-path-rules", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.organization.move_enabled = true;
        profile.organization.rename_enabled = true;
        profile.organization.path_rules = vec![
            PathRule {
                id: "rule-japan".to_owned(),
                label: "Japanese editions".to_owned(),
                condition: "equals(release_country, \"JP\")".to_owned(),
                template: "Japan/{album}/{title}.{ext}".to_owned(),
                multi_disc_template: None,
            },
            PathRule {
                id: "rule-2020".to_owned(),
                label: "2020 releases".to_owned(),
                condition: "equals(year, \"2020\")".to_owned(),
                template: "Year2020/{albumartist}/{album}/{title}.{ext}".to_owned(),
                multi_disc_template: None,
            },
        ];
    })
    .await;

    // 1. Both conditions match -> first rule wins.
    let (jp_album, _) = managed
        .add_album_from("both", &["flac_full_01.flac"], |release| {
            release.country = Some("JP".to_owned());
            release.date = Some("2020-05-01".to_owned());
        })
        .await;
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&jp_album], "rule-1")
        .await;
    let first_dest = items[0].dest_rel.as_deref().expect("first dest");
    assert!(
        first_dest.starts_with("Japan/"),
        "first matching rule wins, got {first_dest}"
    );

    // 2. Only second condition matches -> second rule wins.
    let (year_album, _) = managed
        .add_album_from("second", &["flac_full_02.flac"], |release| {
            release.country = Some("US".to_owned());
            release.date = Some("2020-08-10".to_owned());
        })
        .await;
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&year_album], "rule-2")
        .await;
    let second_dest = items[0].dest_rel.as_deref().expect("second dest");
    assert!(
        second_dest.starts_with("Year2020/"),
        "second rule wins when first is falsy, got {second_dest}"
    );

    // 3. Neither condition matches -> falls back to profile's standard naming script.
    let (fallback_album, _) = managed
        .add_album_from("fallback", &["management_full.flac"], |release| {
            release.country = Some("GB".to_owned());
            release.date = Some("1999-01-01".to_owned());
        })
        .await;
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&fallback_album], "rule-3")
        .await;
    let dest = items[0].dest_rel.as_deref().expect("fallback dest");
    assert!(
        !dest.starts_with("Japan/") && !dest.starts_with("Year2020/"),
        "fallback uses standard naming script, got {dest}"
    );
    let _ = lm::PICARD_ORGANIZER_PROFILE_ID;
}

/// Tag Editor previews, applies, and undoes cleanly on albums with an
/// unconfirmed match, a single unmapped track on a matched album, or a
/// matched album whose cached release row is missing.
#[tokio::test(flavor = "multi_thread")]
async fn tag_editor_works_on_unconfirmed_unmapped_and_missing_release_albums() {
    use droppedneedle_library::management::models::TagEditMode;
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::{TagField, read_fields};

    let managed = ManagedLibrary::start("lib-tag-editor-edge-identities", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
    })
    .await;
    let policy = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");

    let run_edit_and_undo =
        |track_id: String, file: PathBuf, new_title: &'static str, key: &'static str| {
            let management = managed.management();
            let library = managed.library.clone();
            let settings_rev = managed.settings_revision();
            let policy = policy.clone();
            async move {
                let orig = read_fields(track_file(&file))
                    .expect("read orig")
                    .get(&TagField::Title)
                    .cloned()
                    .unwrap_or_default();
                let handle = management
                    .create_tag_edit(
                        TagEditRequest {
                            local_track_id: track_id,
                            mode: TagEditMode::WriteOnce,
                            expected_settings_revision: settings_rev,
                            expected_policy_revision: policy,
                            fields: vec![("title".to_owned(), json!(new_title))],
                            idempotency_key: Some(key.to_owned()),
                        },
                        "admin",
                    )
                    .expect("tag edit preview queued");
                assert!(management_step(&library).await, "tag edit plans ({key})");
                let applied = management_apply(&library, &handle).await;
                assert_eq!(
                    applied.job.state.as_str(),
                    "succeeded",
                    "tag edit apply ({key}) failed: {:?}",
                    applied.job
                );
                assert_eq!(
                    read_fields(track_file(&file))
                        .expect("read after")
                        .get(&TagField::Title),
                    Some(&vec![new_title.to_owned()])
                );
                let undo = management
                    .undo_preview(
                        &handle.job_id,
                        applied.job.row_revision,
                        &format!("undo-{key}"),
                        "admin",
                    )
                    .expect("undo preview");
                assert!(management_step(&library).await, "undo plans ({key})");
                let undone = management_apply(&library, &undo).await;
                assert_eq!(
                    undone.job.state.as_str(),
                    "succeeded",
                    "undo ({key}) failed: {:?}",
                    undone.job
                );
                assert_eq!(
                    read_fields(track_file(&file))
                        .expect("read undone")
                        .get(&TagField::Title)
                        .cloned()
                        .unwrap_or_default(),
                    orig
                );
            }
        };

    // Set up all three albums up front before editing so rescan/identify ticks
    // do not re-queue an earlier edited album.
    let (_mapped_album, mapped_tracks) = managed.add_album("unmapped-track", 1).await;
    let unmapped_track = mapped_tracks[0].clone();
    let unmapped_file = managed.path(&unmapped_track);

    let (missing_rel_album, missing_rel_tracks) = managed.add_album("missing-release", 1).await;
    let missing_rel_track = missing_rel_tracks[0].clone();
    let missing_rel_file = managed.path(&missing_rel_track);

    let unconf_rel = "unconfirmed/01.flac";
    let unconf_file = plant(&managed.music, unconf_rel, "flac_full_01.flac");
    rescan(&managed.library).await;
    let unconf_track = managed
        .library
        .scan_store
        .track_at("music", unconf_rel)
        .unwrap()
        .expect("track");
    let unconf_album = managed
        .library
        .scan_store
        .album_for_track(&unconf_track)
        .unwrap()
        .expect("album");
    let recall = ambiguous_recall(&managed.library.identify_store, &unconf_album);
    managed.scratch.identify.set_recall(recall);
    assert_eq!(managed.library.identification.identify_tick().await, 1);

    // (a) Unconfirmed match (UNCONFIRMED_MATCH): identified, NOT confirmed.
    run_edit_and_undo(
        unconf_track,
        unconf_file,
        "Edited Unconfirmed",
        "tag-edit-unconfirmed",
    )
    .await;

    // (b) Matched album where a single track has no track_identity mapping.
    managed
        .db()
        .execute(
            "DELETE FROM local_track_external_identities WHERE local_track_id = ?1",
            [&unmapped_track],
        )
        .expect("delete track mapping");
    run_edit_and_undo(
        unmapped_track,
        unmapped_file,
        "Edited Unmapped Track",
        "tag-edit-unmapped-track",
    )
    .await;

    // (c) Matched album with populated album + track identity whose cached release row is missing.
    let release_mbid: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&missing_rel_album],
            |row| row.get(0),
        )
        .expect("release_mbid");
    managed
        .db()
        .execute(
            "DELETE FROM library_management_metadata_snapshots WHERE lower(entity_id) = lower(?1)",
            [&release_mbid],
        )
        .expect("evict cached release");
    assert!(
        managed
            .library
            .identify_store
            .release(&release_mbid, None)
            .expect("read release")
            .is_none(),
        "cached release row must be gone"
    );
    run_edit_and_undo(
        missing_rel_track,
        missing_rel_file,
        "Edited Missing Release",
        "tag-edit-missing-release",
    )
    .await;
}

/// Activation dry runs use manual origin in the job table, yet must obey the
/// proposed profile's `identity.unmatched_albums` policy rather than treating
/// unmatched albums as eligible under `Skip`.
#[tokio::test(flavor = "multi_thread")]
async fn activation_dry_run_obeys_unmatched_albums_skip_policy() {
    use droppedneedle_kernel::runtime_config::sections::UnmatchedAlbumsPolicy;
    use droppedneedle_library::management::models::Eligibility;

    let managed = ManagedLibrary::start("lib-activation-skip-unmatched", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.identity.unmatched_albums = UnmatchedAlbumsPolicy::Skip;
    })
    .await;

    let rel = "unmatched-act/01.flac";
    plant(&managed.music, rel, "flac_full_01.flac");
    rescan(&managed.library).await;
    managed.scratch.identify.set_recall(RecallResult::default());
    assert_eq!(managed.library.identification.identify_tick().await, 1);

    let (dry_run, _) = managed.dry_run("dry-run-skip-unmatched", |_| {}).await;
    let items = managed
        .management()
        .items(&dry_run.job_id, -1, 10, &Default::default())
        .expect("items")
        .items;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Blocked,
        "activation dry run with unmatched_albums = Skip must block unmatched album, got {:?}",
        items[0]
    );
}

/// A clean ID3v2.3 MP3 carrying only a trailing ID3v1 tag stays ID3v2.3 after
/// `normalize_tags` strips the trailer, so preview must plan it as `id3v23 = true`
/// and a second preview must report no tag changes.
#[tokio::test(flavor = "multi_thread")]
async fn normalize_tags_on_clean_v23_mp3_with_id3v1_trailer_plans_as_v23() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-norm-v23-trailer", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.organization.move_enabled = false;
        profile.organization.rename_enabled = false;
        profile.metadata.normalize_tags = true;
    })
    .await;

    // Craft a clean ID3v2.3 MP3 (management_full.mp3 has v2.4; build clean v2.3 + ID3v1).
    let (album, tracks) = managed
        .add_album_from("v23-trailer", &["management_full.mp3"], |release| {
            release.original_date = Some("2015-01-12".to_owned());
        })
        .await;
    let file_path = managed.path(&tracks[0]);
    // Re-save as clean ID3v2.3 (already holding `TORY = 2015`) then append an
    // ID3v1 trailer so pass 1 must recognize `original_date = "2015-01-12"` as
    // already held in v2.3 form (`id3v23 = true`) rather than emitting a diff.
    {
        use lofty::TextEncoding;
        use lofty::config::WriteOptions;
        use lofty::file::TaggedFileExt as _;
        use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
        use lofty::tag::{TagExt as _, TagType};
        let tagged = lofty::read_from_path(&file_path).expect("read mp3");
        let v2: Id3v2Tag = tagged
            .tag(TagType::Id3v2)
            .cloned()
            .map(Id3v2Tag::from)
            .expect("v2 tag");
        let mut clean_v23 = Id3v2Tag::new();
        for frame in v2.into_iter() {
            if matches!(frame.id_str(), "TIT2" | "TPE1" | "TALB" | "TPE2" | "TRCK") {
                clean_v23.insert(frame);
            }
        }
        clean_v23.insert(Frame::Text(TextInformationFrame::new(
            FrameId::Valid(std::borrow::Cow::Borrowed("TORY")),
            TextEncoding::Latin1,
            "2015".to_owned(),
        )));
        let mut bytes = Vec::new();
        clean_v23
            .dump_to(&mut bytes, WriteOptions::new().use_id3v23(true))
            .expect("dump v23");
        let orig = std::fs::read(&file_path).expect("read orig");
        bytes.extend_from_slice(crate::library_tags::mp3_audio_tail(&orig));
        let mut id3v1 = vec![0u8; 128];
        id3v1[0..3].copy_from_slice(b"TAG");
        bytes.extend_from_slice(&id3v1);
        std::fs::write(&file_path, &bytes).expect("write v23+v1");
    }
    rescan(&managed.library).await;

    let (first, items) = managed
        .preview(SelectionKind::Albums, &[&album], "norm-v23-1")
        .await;
    assert_eq!(items.len(), 1);
    assert!(items[0].eligibility.writes(), "{:?}", items[0].facts);
    assert!(
        items[0]
            .diff
            .field_mutations
            .iter()
            .all(|m| m.name != "original_date"),
        "clean v2.3 + trailer must plan as id3v23=true so TORY=2015 is already held: {:?}",
        items[0].diff.field_mutations
    );
    let applied = management_apply(&managed.library, &first).await;
    assert_eq!(applied.job.state.as_str(), "succeeded", "{:?}", applied.job);

    // Second preview sees no tag changes because the first planned and wrote v2.3 consistently.
    let (_, second_items) = managed
        .preview(SelectionKind::Albums, &[&album], "norm-v23-2")
        .await;
    assert!(
        !second_items[0].diff.tags_changed,
        "second preview must not loop on clean v2.3 + trailer: {:?}",
        second_items[0].diff.field_mutations
    );
}

/// Organizing a multi-track unmatched (`LocalTags`) album where one track is
/// already in place (`NoChanges`, `desired.plan == None`) and another track
/// moves (`Eligible`, `desired.plan == Some(...)`) must pass `album_gate` and
/// apply cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn partially_changed_unmatched_local_tags_album_applies_cleanly() {
    use droppedneedle_kernel::runtime_config::sections::UnmatchedAlbumsPolicy;
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};

    let managed = ManagedLibrary::start("lib-partial-unmatched-bundle", |profile| {
        profile.metadata.enabled = false;
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.organization.move_enabled = true;
        profile.organization.rename_enabled = true;
        profile.identity.unmatched_albums = UnmatchedAlbumsPolicy::LocalTags;
    })
    .await;

    plant(
        &managed.music,
        "unmatched-partial/01.flac",
        "flac_full_01.flac",
    );
    plant(
        &managed.music,
        "unmatched-partial/02.flac",
        "flac_full_02.flac",
    );
    rescan(&managed.library).await;
    managed.scratch.identify.set_recall(RecallResult::default());
    assert_eq!(managed.library.identification.identify_tick().await, 1);

    let track1 = managed
        .library
        .scan_store
        .track_at("music", "unmatched-partial/01.flac")
        .unwrap()
        .expect("track 1 indexed");
    let album = managed
        .library
        .scan_store
        .album_for_track(&track1)
        .unwrap()
        .expect("album");

    // Organize both tracks once so both live at their exact target paths.
    let (initial, initial_items) = managed
        .preview(
            SelectionKind::Albums,
            &[&album],
            "partial-unmatched-initial",
        )
        .await;
    assert_eq!(initial_items.len(), 2);
    let initial_applied = management_apply(&managed.library, &initial).await;
    assert_eq!(
        initial_applied.job.state.as_str(),
        "succeeded",
        "{:?}",
        initial_applied.job
    );

    let track2_dest = initial_items[1]
        .dest_rel
        .clone()
        .expect("track 2 destination");
    let track2_abs = managed.music.join(&track2_dest);
    let wrong_abs = track2_abs
        .parent()
        .expect("album folder")
        .join("02 - wrong name.flac");
    std::fs::rename(&track2_abs, &wrong_abs).expect("rename track 2");

    // Rescan and settle identification so the album remains unmatched, with
    // track 1 already in place and only track 2 needing a rename.
    rescan(&managed.library).await;
    managed.scratch.identify.set_recall(RecallResult::default());
    let _ = managed.library.identification.identify_tick().await;

    let (partial, partial_items) = managed
        .preview(SelectionKind::Albums, &[&album], "partial-unmatched-apply")
        .await;
    assert_eq!(partial_items.len(), 2, "{partial_items:?}");
    let unchanged_count = partial_items
        .iter()
        .filter(|item| {
            item.eligibility == Eligibility::Eligible
                && !item.diff.path_changed
                && !item.diff.tags_changed
        })
        .count();
    let moving_count = partial_items
        .iter()
        .filter(|item| item.eligibility == Eligibility::Eligible && item.diff.path_changed)
        .count();
    assert_eq!(
        (unchanged_count, moving_count),
        (1, 1),
        "expected 1 unchanged track and 1 moving track, got {partial_items:?}"
    );

    // Verify one track has `desired.plan == None` (unchanged) and the other
    // carries a `local:` publish plan.
    assert_eq!(
        partial_items
            .iter()
            .filter(|item| item.desired.plan.is_none())
            .count(),
        1,
        "expected 1 track with desired.plan = None, got {partial_items:?}"
    );
    assert_eq!(
        partial_items
            .iter()
            .filter(|item| {
                item.desired
                    .plan
                    .as_ref()
                    .is_some_and(|p| p.identity.release_mbid.starts_with("local:"))
            })
            .count(),
        1,
        "expected 1 track with local: desired.plan, got {partial_items:?}"
    );

    let applied = management_apply(&managed.library, &partial).await;
    assert_eq!(
        applied.job.state.as_str(),
        "succeeded",
        "partially changed unmatched bundle must apply cleanly: job={:?} items={:?}",
        applied.job,
        managed
            .management()
            .items(&partial.job_id, -1, 10, &Default::default())
            .ok()
    );
    assert!(track2_abs.exists(), "track 2 restored to target path");
    assert!(!wrong_abs.exists(), "wrong filename removed");
}

/// Immediate 1-click tag editing (`apply_immediately: true`) works on an
/// unmatched album through the management worker (never publishing inline),
/// refuses `ResetCanonical` on an unmatched track, and undoes cleanly.
#[tokio::test]
async fn tag_edit_apply_immediately_succeeds_on_unmatched_album_and_undoes_cleanly() {
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::management::models::{
        TagEditMode, UndoMode, UndoOutcome, UndoRequest,
    };
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::read_document_bytes;

    let read_title = |path: &std::path::Path| -> Vec<String> {
        let bytes = std::fs::read(path).expect("read audio bytes");
        read_document_bytes(path, &bytes)
            .expect("parse tags")
            .values
            .get(&TagField::Title)
            .cloned()
            .unwrap_or_default()
    };

    let managed = ManagedLibrary::start("lib-tag-edit-immediate-unmatched", |_| {}).await;
    plant(
        &managed.music,
        "unmatched-edit/01.flac",
        "flac_full_01.flac",
    );
    rescan(&managed.library).await;
    managed.scratch.identify.set_recall(RecallResult::default());
    assert_eq!(managed.library.identification.identify_tick().await, 1);

    let track_id = managed
        .library
        .scan_store
        .track_at("music", "unmatched-edit/01.flac")
        .unwrap()
        .expect("track indexed");
    let track_path = managed.music.join("unmatched-edit/01.flac");
    let before_title = read_title(&track_path);

    let management = managed.management();
    let editor = management.tag_editor(&track_id).expect("tag editor loads");
    assert!(editor.local_tags, "unmatched album edits via local tags");
    assert!(!editor.accepted_identity);

    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");

    // Save an override on the unmatched track first so ResetCanonical exercises
    // the edition gate rather than stopping on "no override exists".
    let saved_override = management
        .submit_tag_edit(
            TagEditRequest {
                local_track_id: track_id.clone(),
                mode: TagEditMode::SaveOverride,
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: policy_rev.clone(),
                fields: vec![("title".to_owned(), json!("Saved Unmatched Override"))],
                idempotency_key: Some("save-override-unmatched".to_owned()),
            },
            true,
            "admin",
        )
        .expect("save override on unmatched track queued");
    assert_eq!(saved_override.state, OperationState::Queued);
    while management_step(&managed.library).await {}
    assert_eq!(
        management
            .detail(&saved_override.job_id)
            .expect("override detail")
            .job
            .state,
        OperationState::Succeeded
    );
    assert_eq!(
        read_title(&track_path),
        vec!["Saved Unmatched Override".to_owned()]
    );
    let title_before_write_once = read_title(&track_path);

    // ResetCanonical still requires a real edition and must refuse unmatched
    // tracks even when an override row exists.
    let reset_refused = management.submit_tag_edit(
        TagEditRequest {
            local_track_id: track_id.clone(),
            mode: TagEditMode::ResetCanonical,
            expected_settings_revision: managed.settings_revision(),
            expected_policy_revision: policy_rev.clone(),
            fields: vec![("title".to_owned(), serde_json::Value::Null)],
            idempotency_key: Some("reset-unmatched".to_owned()),
        },
        true,
        "admin",
    );
    assert!(
        matches!(
            reset_refused,
            Err(droppedneedle_library::management::models::ManagementError::Conflict(_))
        ),
        "ResetCanonical must return Conflict on an unmatched album with an existing override, got {reset_refused:?}"
    );
    let _ = before_title;

    // Immediate tag edit queues via the worker without touching disk inline.
    let handle = management
        .submit_tag_edit(
            TagEditRequest {
                local_track_id: track_id.clone(),
                mode: TagEditMode::WriteOnce,
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: policy_rev,
                fields: vec![("title".to_owned(), json!("Edited Live Title"))],
                idempotency_key: Some("immediate-unmatched-edit".to_owned()),
            },
            true,
            "admin",
        )
        .expect("immediate tag edit queued");
    assert_eq!(handle.state, OperationState::Queued);
    assert_eq!(
        read_title(&track_path),
        title_before_write_once,
        "immediate tag edit must execute through the management worker, not inline"
    );

    while management_step(&managed.library).await {}
    let applied = management.detail(&handle.job_id).expect("detail");
    assert_eq!(applied.job.state, OperationState::Succeeded);
    assert_eq!(
        read_title(&track_path),
        vec!["Edited Live Title".to_owned()]
    );

    // Direct 1-click undo puts the previous title back cleanly.
    let undone = management
        .undo(
            &handle.job_id,
            UndoRequest {
                expected_row_revision: applied.job.row_revision,
                idempotency_key: "undo-immediate-edit".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: None,
            },
            "admin",
        )
        .expect("direct undo queued");
    let undo_job_id = match undone {
        UndoOutcome::Queued {
            job_id,
            bundle_count,
            ..
        } => {
            assert_eq!(bundle_count, 1);
            job_id
        }
        other => panic!("expected Queued undo outcome, got {other:?}"),
    };
    while management_step(&managed.library).await {}
    assert_eq!(
        management
            .detail(&undo_job_id)
            .expect("undo detail")
            .job
            .state,
        OperationState::Succeeded
    );
    assert_eq!(read_title(&track_path), title_before_write_once);
}

/// Direct undo executes immediately when 100% clean, returns `NeedsReview`
/// without consuming `idempotency_key` when mixed, and allows undoing
/// remaining bundles after a partial undo.
#[tokio::test]
async fn direct_undo_executes_when_clean_returns_needs_review_when_mixed_and_allows_remaining_bundles()
 {
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::management::models::{
        SelectionKind, UndoMode, UndoOutcome, UndoRequest,
    };
    use droppedneedle_library::tags::{TagEdit, TagField, save_tags};

    let managed = ManagedLibrary::start("lib-direct-undo-mixed-partial", |profile| {
        profile.genres.enabled = false;
        profile.organization.move_enabled = true;
        profile.organization.rename_enabled = true;
    })
    .await;
    let (_album_a, tracks_a) = managed.add_album("first", 1).await;
    let (_album_b, tracks_b) = managed.add_album("second", 1).await;

    let (preview, items) = managed
        .preview(SelectionKind::Roots, &["music"], "apply-both-albums")
        .await;
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(
        items.iter().all(|item| item.eligibility.writes()),
        "both items must be writable: {items:?}"
    );
    let bundles: std::collections::BTreeSet<i64> =
        items.iter().map(|item| item.bundle_ordinal).collect();
    assert_eq!(bundles.len(), 2, "expected 2 bundles, got {items:?}");
    let applied = management_apply(&managed.library, &preview).await;
    assert_eq!(applied.job.state, OperationState::Succeeded);
    assert_eq!(
        applied.job.succeeded_count, 2,
        "both albums must apply cleanly: {:?}",
        applied.job
    );

    let path_a = managed.path(&tracks_a[0]);
    let path_b = managed.path(&tracks_b[0]);
    let post_apply_b_bytes = std::fs::read(&path_b).expect("read post-apply b");

    // Externally edit bundle 1's file so bundle 0 is clean and bundle 1 is blocked.
    save_tags(
        &path_b,
        &[TagEdit::new(
            TagField::Comment,
            vec!["edited outside app".to_owned()],
        )],
    )
    .expect("external edit on b");

    let management = managed.management();
    let row_rev = management
        .detail(&preview.job_id)
        .expect("detail")
        .job
        .row_revision;

    // 1) Mixed direct undo returns NeedsReview and does NOT consume the key.
    let mixed = management
        .undo(
            &preview.job_id,
            UndoRequest {
                expected_row_revision: row_rev,
                idempotency_key: "mixed-undo-key".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: None,
            },
            "admin",
        )
        .expect("mixed direct undo returns NeedsReview");
    let (clean_ordinal, blocked_ordinal) = match mixed {
        UndoOutcome::NeedsReview {
            clean_bundles,
            blocked_bundles,
        } => {
            assert_eq!(clean_bundles.len(), 1, "{clean_bundles:?}");
            assert_eq!(blocked_bundles.len(), 1, "{blocked_bundles:?}");
            (
                clean_bundles[0].bundle_ordinal,
                blocked_bundles[0].bundle_ordinal,
            )
        }
        other => panic!("expected NeedsReview, got {other:?}"),
    };

    // 2) Reusing the exact same `idempotency_key` for the clean subset succeeds.
    let clean_only = management
        .undo(
            &preview.job_id,
            UndoRequest {
                expected_row_revision: row_rev,
                idempotency_key: "mixed-undo-key".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: Some(vec![clean_ordinal]),
            },
            "admin",
        )
        .expect("clean subset undo queued with reused key");
    let undo1_job_id = match clean_only {
        UndoOutcome::Queued {
            job_id,
            bundle_count,
            ..
        } => {
            assert_eq!(bundle_count, 1);
            job_id
        }
        other => panic!("expected Queued for clean subset, got {other:?}"),
    };
    while management_step(&managed.library).await {}
    assert_eq!(
        management.detail(&undo1_job_id).expect("undo1").job.state,
        OperationState::Succeeded
    );
    assert!(
        !path_a.exists() || managed.path(&tracks_a[0]).exists(),
        "clean bundle restored"
    );

    // 2b) Overview still lists the apply job as undoable while one bundle remains.
    let overview_partial = management.overview().expect("overview after partial");
    assert_eq!(
        overview_partial
            .recent_undoable_apply
            .as_ref()
            .map(|item| item.job_id.as_str()),
        Some(preview.job_id.as_str()),
        "partially undone apply must remain visible in recent_undoable_apply"
    );

    // 2c) Replaying the exact same idempotency key returns the completed undo.
    let replayed_undo1 = management
        .undo(
            &preview.job_id,
            UndoRequest {
                expected_row_revision: row_rev,
                idempotency_key: "mixed-undo-key".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: Some(vec![clean_ordinal]),
            },
            "admin",
        )
        .expect("replay of completed undo succeeds");
    match replayed_undo1 {
        UndoOutcome::Queued {
            job_id, existing, ..
        } => {
            assert_eq!(job_id, undo1_job_id);
            assert!(existing);
        }
        other => panic!("expected replayed Queued undo, got {other:?}"),
    }

    // 2d) Explicitly requesting an already-undone bundle (alone or mixed with
    //     a remaining bundle) must return 409 Conflict instead of silently
    //     dropping the already-undone ordinal.
    let row_rev_partial = management
        .detail(&preview.job_id)
        .expect("detail partial")
        .job
        .row_revision;
    let re_undo_done = management.undo(
        &preview.job_id,
        UndoRequest {
            expected_row_revision: row_rev_partial,
            idempotency_key: "re-undo-already-done".to_owned(),
            mode: UndoMode::Direct,
            bundle_ordinals: Some(vec![clean_ordinal]),
        },
        "admin",
    );
    assert!(
        matches!(
            re_undo_done,
            Err(droppedneedle_library::management::models::ManagementError::Conflict(_))
        ),
        "requesting an already-undone bundle must return Conflict, got {re_undo_done:?}"
    );
    let re_undo_mixed = management.undo(
        &preview.job_id,
        UndoRequest {
            expected_row_revision: row_rev_partial,
            idempotency_key: "re-undo-mixed-done".to_owned(),
            mode: UndoMode::Direct,
            bundle_ordinals: Some(vec![clean_ordinal, blocked_ordinal]),
        },
        "admin",
    );
    assert!(
        matches!(
            re_undo_mixed,
            Err(droppedneedle_library::management::models::ManagementError::Conflict(_))
        ),
        "requesting a set containing an already-undone bundle must return Conflict, got {re_undo_mixed:?}"
    );

    // 2e) Preview undo replay while still Planning reports the real non-zero
    //     bundle_count rather than 0.
    let preview_undo = management
        .undo(
            &preview.job_id,
            UndoRequest {
                expected_row_revision: row_rev_partial,
                idempotency_key: "preview-undo-replay".to_owned(),
                mode: UndoMode::Preview,
                bundle_ordinals: Some(vec![blocked_ordinal]),
            },
            "admin",
        )
        .expect("preview undo queued");
    let preview_undo_id = match preview_undo {
        UndoOutcome::Preview {
            handle,
            bundle_count,
            ..
        } => {
            assert!(!handle.existing);
            assert_eq!(bundle_count, 1);
            handle.job_id
        }
        other => panic!("expected Preview undo outcome, got {other:?}"),
    };
    let preview_undo_replay = management
        .undo(
            &preview.job_id,
            UndoRequest {
                expected_row_revision: row_rev_partial,
                idempotency_key: "preview-undo-replay".to_owned(),
                mode: UndoMode::Preview,
                bundle_ordinals: Some(vec![blocked_ordinal]),
            },
            "admin",
        )
        .expect("preview undo replay while Planning");
    match preview_undo_replay {
        UndoOutcome::Preview {
            handle,
            bundle_count,
            ..
        } => {
            assert_eq!(handle.job_id, preview_undo_id);
            assert!(handle.existing);
            assert_eq!(
                bundle_count, 1,
                "replaying a Planning preview undo must preserve non-zero bundle_count"
            );
        }
        other => panic!("expected Preview undo replay, got {other:?}"),
    }
    while management_step(&managed.library).await {}
    let preview_undo_rev = management
        .detail(&preview_undo_id)
        .expect("preview undo detail")
        .job
        .row_revision;
    management
        .discard(&preview_undo_id, preview_undo_rev)
        .expect("discard preview undo");

    // 3) Restore bundle 1's file back to post-apply bytes; remaining bundle
    //    must now undo cleanly (no partial-undo lockout).
    std::fs::write(&path_b, &post_apply_b_bytes).expect("restore post-apply b");
    let row_rev_after = management
        .detail(&preview.job_id)
        .expect("detail after partial")
        .job
        .row_revision;
    let remaining = management
        .undo(
            &preview.job_id,
            UndoRequest {
                expected_row_revision: row_rev_after,
                idempotency_key: "undo-remaining-bundle".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: Some(vec![blocked_ordinal]),
            },
            "admin",
        )
        .expect("remaining bundle undo queued");
    let undo2_job_id = match remaining {
        UndoOutcome::Queued {
            job_id,
            bundle_count,
            ..
        } => {
            assert_eq!(bundle_count, 1);
            job_id
        }
        other => panic!("expected Queued for remaining bundle, got {other:?}"),
    };
    while management_step(&managed.library).await {}
    assert_eq!(
        management.detail(&undo2_job_id).expect("undo2").job.state,
        OperationState::Succeeded
    );

    // 4) Once all bundles are undone, overview no longer lists the apply job
    //    and another undo is refused as already undone.
    let overview_done = management.overview().expect("overview after all undone");
    assert_ne!(
        overview_done
            .recent_undoable_apply
            .as_ref()
            .map(|item| item.job_id.as_str()),
        Some(preview.job_id.as_str()),
        "fully undone apply must no longer appear in recent_undoable_apply"
    );
    let row_rev_final = management
        .detail(&preview.job_id)
        .expect("detail final")
        .job
        .row_revision;
    let exhausted = management.undo(
        &preview.job_id,
        UndoRequest {
            expected_row_revision: row_rev_final,
            idempotency_key: "undo-after-all-done".to_owned(),
            mode: UndoMode::Direct,
            bundle_ordinals: None,
        },
        "admin",
    );
    assert!(
        exhausted.is_err(),
        "undo after every bundle is undone must be refused"
    );
}

/// Narrowing drift on an active root auto-repins without confirmation,
/// widening drift still refuses without confirmation, and editing an unrelated
/// root's policy keeps the first root active.
#[tokio::test]
async fn classify_drift_auto_repins_narrowing_and_unrelated_root_policy_stays_active() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule,
    };
    use droppedneedle_library::management::overview::RootActivationState;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("lib-drift-repin-per-root", |profile| {
        profile.genres.enabled = true;
        profile.artwork.embedded_enabled = false;
    })
    .await;
    managed.add_album("first", 1).await;

    // Add a second independent library folder `extra`.
    let extra_dir = managed.scratch.join("extra");
    std::fs::create_dir_all(&extra_dir).expect("extra dir");
    managed
        .library
        .scans
        .add_root(
            Some("extra".to_owned()),
            extra_dir.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("add extra root");
    drain_scans(&managed.library).await;

    // Activate automatic management on `music` (pinned to per-root policy rev).
    managed.activate().await;
    let overview_before = managed.management().overview().expect("overview before");
    let music_health = overview_before
        .roots
        .iter()
        .find(|r| r.root_id == "music")
        .expect("music root");
    assert_eq!(music_health.activation_state, RootActivationState::Active);

    // 1) Edit `extra` (unrelated root) — `music` must stay `active`.
    let mut lib_settings = (**managed.library.settings.library.read().expect("lib")).clone();
    if let Some(extra) = lib_settings
        .library_roots
        .iter_mut()
        .find(|r| r.id == "extra")
    {
        extra.rules.push(LibraryPathRule {
            id: "rule-extra".to_owned(),
            relative_path: "sub".to_owned(),
            policy: IdentificationPolicy::LocalMetadata,
        });
    }
    let normalized = droppedneedle_library::policy::normalize(&lib_settings).expect("normalize");
    managed
        .library
        .settings
        .store()
        .save_secret_blocking(normalized)
        .expect("save extra rule");

    let overview_after_extra = managed
        .management()
        .overview()
        .expect("overview after extra");
    let music_health = overview_after_extra
        .roots
        .iter()
        .find(|r| r.root_id == "music")
        .expect("music root");
    assert_eq!(
        music_health.activation_state,
        RootActivationState::Active,
        "editing an unrelated root must not invalidate music's activation"
    );

    // 2) Narrowing edit (turning genres OFF) saves directly and auto-repins `music`.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut narrowed = current.settings.clone();
    let picard = narrowed
        .profiles
        .iter_mut()
        .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile");
    picard.genres.enabled = false;
    let saved = managed
        .library
        .management_settings
        .save_settings(narrowed, &current.settings_revision)
        .expect("narrowing change saves without re-confirmation");
    let overview_narrowed = managed.management().overview().expect("overview narrowed");
    let music_health = overview_narrowed
        .roots
        .iter()
        .find(|r| r.root_id == "music")
        .expect("music root");
    assert_eq!(
        music_health.activation_state,
        RootActivationState::Active,
        "narrowing change must auto-repin active root"
    );

    // 3) Widening edit (turning embedded artwork ON) without confirmation is refused.
    let mut widened = saved.settings.clone();
    let picard = widened
        .profiles
        .iter_mut()
        .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile");
    picard.artwork.embedded_enabled = true;
    let refused = managed
        .library
        .management_settings
        .save_settings(widened, &saved.settings_revision);
    assert!(
        refused.is_err(),
        "widening change on active root must require confirmation"
    );
}

/// Stateless 5-album activation preflight writes zero jobs or blobs, confirms
/// activation cleanly, and `organize_existing: true` queues a Manual Direct
/// Organize run even when `automatic_scan_discovered` is false.
#[tokio::test]
async fn activation_preflight_5_album_sample_confirms_and_organize_existing_works_without_scan_trigger()
 {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationPreflightProof, ActivationPreflightRequest,
    };
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("lib-preflight-confirm-organize", |profile| {
        profile.genres.enabled = false;
    })
    .await;
    for idx in 0..6 {
        managed.add_album(&format!("album-{idx}"), 1).await;
    }
    // Add one unmatched album so we verify preflight's waiting_unorganized_albums
    // matches overview's waiting_clean_albums (6) rather than total_root_albums (7).
    let unmatched_file = plant(
        &managed.music,
        "UnmatchedSample/01.flac",
        "management_full.flac",
    );
    droppedneedle_library::tags::save_tags(
        &unmatched_file,
        &[
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::Album,
                vec!["Unmatched Sample".to_owned()],
            ),
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::Title,
                vec!["Track 1".to_owned()],
            ),
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::MusicBrainzReleaseId,
                Vec::new(),
            ),
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::MusicBrainzReleaseGroupId,
                Vec::new(),
            ),
        ],
    )
    .expect("unmatched sample tagged");
    rescan(&managed.library).await;
    let unmatched_id: String = managed
        .db()
        .query_row(
            "SELECT id FROM local_albums WHERE title = 'Unmatched Sample'",
            [],
            |row| row.get(0),
        )
        .expect("unmatched sample id");
    managed
        .db()
        .execute(
            "INSERT INTO library_album_match_state \
             (local_album_id, state, reason_code, updated_at) \
             VALUES (?1, 'unmatched', 'NO_CANDIDATE', 1)",
            [&unmatched_id],
        )
        .expect("flag unmatched sample");

    let jobs_before = managed.count("SELECT COUNT(*) FROM library_operation_jobs");
    let blobs_before = managed.count("SELECT COUNT(*) FROM library_publish_blob_refs");

    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut proposed = current.settings.clone();
    proposed.root_assignments.retain(|a| a.root_id != "music");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            enabled: true,
            profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: false,
            ..LibraryManagementRootAssignment::default()
        });
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");

    let management = managed.management();
    let preflight = tokio::task::spawn_blocking({
        let management = management.clone();
        let proposed = proposed.clone();
        let expected_settings_revision = current.settings_revision.clone();
        move || {
            management.activation_preflight(
                ActivationPreflightRequest {
                    root_id: "music".to_owned(),
                    settings: proposed,
                    expected_settings_revision,
                    expected_policy_revision: policy_rev,
                    sample_size: Some(5),
                },
                "admin",
            )
        }
    })
    .await
    .expect("spawn_blocking preflight")
    .expect("preflight succeeds");
    let overview_before = management.overview().expect("overview before preflight");
    let music_before = overview_before
        .roots
        .iter()
        .find(|r| r.root_id == "music")
        .expect("music root summary");
    assert_eq!(preflight.total_root_albums, 7);
    assert_eq!(preflight.waiting_unorganized_albums, 6);
    assert_eq!(
        preflight.waiting_unorganized_albums as i64,
        music_before.waiting_clean_albums
    );
    assert_eq!(preflight.sampled_albums.len(), 5);
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_operation_jobs"),
        jobs_before,
        "preflight must write zero operation jobs"
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_publish_blob_refs"),
        blobs_before,
        "preflight must write zero blob refs"
    );

    let confirmed = management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: Vec::new(),
                preflight_proofs: vec![ActivationPreflightProof {
                    root_id: preflight.root_id,
                    preflight_token: preflight.preflight_token,
                    proposed_settings_revision: preflight.proposed_settings_revision,
                    profile_revision: preflight.profile_revision,
                    naming_revision: preflight.naming_revision,
                    root_policy_revision: preflight.root_policy_revision,
                    expires_at: Some(preflight.expires_at),
                }],
                expected_settings_revision: current.settings_revision,
                confirmation: true,
                organize_existing: true,
            },
            "admin",
        )
        .expect("preflight confirmation succeeds");

    let organize_job_id = confirmed
        .organize_job_id
        .expect("organize_existing must enqueue a Direct Organize job");
    let detail = management
        .detail(&organize_job_id)
        .expect("organize detail");
    assert_eq!(
        detail.origin, "manual",
        "organize_existing must run as Manual Direct Organize, not automatic queue"
    );

    while management_step(&managed.library).await {}
    let finished = management
        .detail(&organize_job_id)
        .expect("finished organize detail");
    assert_eq!(finished.job.state, OperationState::Succeeded);
    assert_eq!(finished.job.succeeded_count, 6);
}

/// Tag-edit idempotency keys replay cleanly even after the override row is
/// created, updated, or deleted, complete no-op immediate saves atomically, and
/// reject cross-mode (`apply_immediately` true vs false) collisions with 409.
#[tokio::test]
async fn tag_edit_idempotency_replay_across_override_mutations_and_mode_collision() {
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::management::models::{ManagementError, TagEditMode};
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use serde_json::json;

    let managed = ManagedLibrary::start("lib-tag-edit-idempotency", |_| {}).await;
    let (_album_id, track_ids) = managed.add_album("replay-album", 1).await;
    let track_id = track_ids[0].clone();
    let management = managed.management();
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");

    // 1) Immediate SaveOverride succeeds and replays after the override row now exists.
    let save_req = || TagEditRequest {
        local_track_id: track_id.clone(),
        mode: TagEditMode::SaveOverride,
        expected_settings_revision: managed.settings_revision(),
        expected_policy_revision: policy_rev.clone(),
        fields: vec![("title".to_owned(), json!("Override Replay Title"))],
        idempotency_key: Some("idem-save-1".to_owned()),
    };
    let first = management
        .submit_tag_edit(save_req(), true, "admin")
        .expect("first immediate save");
    assert!(!first.existing);
    assert_eq!(first.state, OperationState::Queued);
    while management_step(&managed.library).await {}
    assert_eq!(
        management.detail(&first.job_id).expect("first").job.state,
        OperationState::Succeeded
    );

    let replayed = management
        .submit_tag_edit(save_req(), true, "admin")
        .expect("replay after override creation must succeed");
    assert!(replayed.existing);
    assert_eq!(replayed.job_id, first.job_id);

    // 2) Cross-mode collision: reusing immediate key on preview mode returns 409.
    let cross_to_preview = management.submit_tag_edit(save_req(), false, "admin");
    assert!(
        matches!(cross_to_preview, Err(ManagementError::Conflict(_))),
        "reusing an immediate key for preview mode must return Conflict, got {cross_to_preview:?}"
    );

    // 3) No-op immediate SaveOverride (title already matches disk) completes
    //    atomically as Succeeded without needing the worker and replays cleanly.
    let noop_req = || TagEditRequest {
        local_track_id: track_id.clone(),
        mode: TagEditMode::SaveOverride,
        expected_settings_revision: managed.settings_revision(),
        expected_policy_revision: policy_rev.clone(),
        fields: vec![("title".to_owned(), json!("Override Replay Title"))],
        idempotency_key: Some("idem-noop-1".to_owned()),
    };
    let noop = management
        .submit_tag_edit(noop_req(), true, "admin")
        .expect("no-op immediate save");
    assert!(!noop.existing);
    assert_eq!(noop.state, OperationState::Succeeded);
    let noop_replay = management
        .submit_tag_edit(noop_req(), true, "admin")
        .expect("no-op replay");
    assert!(noop_replay.existing);
    assert_eq!(noop_replay.job_id, noop.job_id);

    // 4) Preview SaveOverride key reused for immediate mode returns 409.
    let preview_req = || TagEditRequest {
        local_track_id: track_id.clone(),
        mode: TagEditMode::SaveOverride,
        expected_settings_revision: managed.settings_revision(),
        expected_policy_revision: policy_rev.clone(),
        fields: vec![("title".to_owned(), json!("Preview Mode Title"))],
        idempotency_key: Some("idem-preview-1".to_owned()),
    };
    let preview_handle = management
        .submit_tag_edit(preview_req(), false, "admin")
        .expect("preview save");
    assert!(!preview_handle.existing);
    let cross_to_immediate = management.submit_tag_edit(preview_req(), true, "admin");
    assert!(
        matches!(cross_to_immediate, Err(ManagementError::Conflict(_))),
        "reusing a preview key for immediate mode must return Conflict, got {cross_to_immediate:?}"
    );

    // 5) Immediate ResetCanonical succeeds (deleting the override row) and
    //    replays cleanly even though the override row no longer exists.
    let reset_req = || TagEditRequest {
        local_track_id: track_id.clone(),
        mode: TagEditMode::ResetCanonical,
        expected_settings_revision: managed.settings_revision(),
        expected_policy_revision: policy_rev.clone(),
        fields: vec![("title".to_owned(), serde_json::Value::Null)],
        idempotency_key: Some("idem-reset-1".to_owned()),
    };
    let reset = management
        .submit_tag_edit(reset_req(), true, "admin")
        .expect("immediate reset");
    assert!(!reset.existing);
    while management_step(&managed.library).await {}
    assert_eq!(
        management.detail(&reset.job_id).expect("reset").job.state,
        OperationState::Succeeded
    );
    let reset_replay = management
        .submit_tag_edit(reset_req(), true, "admin")
        .expect("replay after ResetCanonical deleted the override must succeed");
    assert!(reset_replay.existing);
    assert_eq!(reset_replay.job_id, reset.job_id);
}

/// A folder whose activation became stale after its own policy changed must not
/// be silently re-activated by a subsequent narrowing Library Management save.
#[tokio::test]
async fn stale_root_after_policy_change_is_not_reactivated_by_narrowing_save() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule,
    };
    use droppedneedle_library::management::overview::RootActivationState;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("lib-stale-policy-no-repin", |profile| {
        profile.genres.enabled = true;
    })
    .await;
    managed.add_album("first", 1).await;
    managed.activate().await;

    let overview_active = managed.management().overview().expect("overview active");
    assert_eq!(
        overview_active
            .roots
            .iter()
            .find(|r| r.root_id == "music")
            .expect("music root")
            .activation_state,
        RootActivationState::Active
    );

    // Change `music`'s own library path rules so its activation_policy_revision
    // is now stale and requires reconfirmation.
    let mut lib_settings = (**managed.library.settings.library.read().expect("lib")).clone();
    let music = lib_settings
        .library_roots
        .iter_mut()
        .find(|r| r.id == "music")
        .expect("music root settings");
    music.rules.push(LibraryPathRule {
        id: "rule-music-local".to_owned(),
        relative_path: "untouched".to_owned(),
        policy: IdentificationPolicy::LocalMetadata,
    });
    let normalized = droppedneedle_library::policy::normalize(&lib_settings).expect("normalize");
    managed
        .library
        .settings
        .store()
        .save_secret_blocking(normalized)
        .expect("save music rule");

    let overview_stale = managed.management().overview().expect("overview stale");
    assert_eq!(
        overview_stale
            .roots
            .iter()
            .find(|r| r.root_id == "music")
            .expect("music root")
            .activation_state,
        RootActivationState::Stale
    );

    // A narrowing save (genres off) must NOT silently refresh music's stale pin.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut narrowed = current.settings.clone();
    narrowed
        .profiles
        .iter_mut()
        .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard")
        .genres
        .enabled = false;
    let outcome = managed
        .library
        .management_settings
        .save_settings(narrowed, &current.settings_revision);
    if outcome.is_ok() {
        let overview_after = managed.management().overview().expect("overview after");
        let music_after = overview_after
            .roots
            .iter()
            .find(|r| r.root_id == "music")
            .expect("music root");
        assert_eq!(
            music_after.activation_state,
            RootActivationState::Stale,
            "narrowing save must never reactivate a root whose policy pin is stale"
        );
    }
}

/// Confirming activation for multiple roots with different assigned profiles
/// and `organize_existing: true` organizes every root under its own assigned
/// profile rather than falling back to the default profile.
#[tokio::test]
async fn activation_confirm_organize_existing_uses_each_roots_assigned_profile() {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagementRootAssignment, NamingScript,
    };
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationPreflightProof, ActivationPreflightRequest, PreflightStratum,
    };
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::{TagEdit, save_tags};

    let managed = ManagedLibrary::start("lib-multi-root-organize-profiles", |profile| {
        profile.genres.enabled = false;
        profile.organization.move_enabled = true;
        profile.organization.rename_enabled = true;
    })
    .await;
    let (_album_music, tracks_music) = managed.add_album("music-album", 1).await;

    // Add a second root `extra` with its own matched, confirmed album.
    let extra_dir = managed.scratch.join("extra");
    std::fs::create_dir_all(&extra_dir).expect("extra dir");
    managed
        .library
        .scans
        .add_root(
            Some("extra".to_owned()),
            extra_dir.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("add extra root");
    let extra_file = plant(&extra_dir, "extra-album/01.flac", "management_full.flac");
    save_tags(
        &extra_file,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Extra Track".to_owned()]),
            TagEdit::verbatim(TagField::Album, vec!["Extra Album".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("retag extra");
    rescan(&managed.library).await;
    let extra_track_id = managed
        .library
        .scan_store
        .track_at("extra", "extra-album/01.flac")
        .unwrap()
        .expect("extra track indexed");
    let extra_album_id = managed
        .library
        .scan_store
        .album_for_track(&extra_track_id)
        .unwrap()
        .expect("extra album");
    let mut recall = ambiguous_recall(&managed.library.identify_store, &extra_album_id);
    for (idx, release) in recall.releases.iter_mut().enumerate() {
        release.id = format!("22222222-{idx:04x}-4111-8111-111111111111");
        release.release_group_id = format!("rg-extra-{idx}");
    }
    managed.scratch.identify.set_recall(recall);
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    crate::common::library::operations(&managed.library)
        .confirm_match(
            &extra_album_id,
            shown_revision(&managed.library, &extra_album_id),
            "admin",
        )
        .expect("confirm extra match");

    // Define a distinct naming script + second profile for `extra`, and a
    // distinct naming prefix for the default Picard profile on `music`.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut proposed = current.settings.clone();
    if let Some(script) = proposed
        .naming_scripts
        .iter_mut()
        .find(|s| s.id == lm::PICARD_NAMING_SCRIPT_ID)
    {
        script.source = "MusicLayout/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned();
        script.revision = "rev-music-layout".to_owned();
    }
    const EXTRA_SCRIPT_ID: &str = "33333333-3333-4333-8333-333333333333";
    const EXTRA_PROFILE_ID: &str = "44444444-4444-4444-8444-444444444444";
    proposed.naming_scripts.push(NamingScript {
        id: EXTRA_SCRIPT_ID.to_owned(),
        name: "Extra Layout".to_owned(),
        source: "ExtraLayout/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
        revision: "rev-extra-layout".to_owned(),
        preset_origin: None,
        preset_version: None,
    });
    let mut extra_profile = proposed
        .profiles
        .iter()
        .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile")
        .clone();
    extra_profile.id = EXTRA_PROFILE_ID.to_owned();
    extra_profile.name = "Extra Profile".to_owned();
    extra_profile.preset_origin = None;
    extra_profile.preset_version = None;
    extra_profile.organization.naming_script_id = EXTRA_SCRIPT_ID.to_owned();
    proposed.profiles.push(extra_profile);

    proposed
        .root_assignments
        .retain(|a| a.root_id != "music" && a.root_id != "extra");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            enabled: true,
            profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: false,
            ..LibraryManagementRootAssignment::default()
        });
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "extra".to_owned(),
            enabled: true,
            profile_id: Some(EXTRA_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: false,
            ..LibraryManagementRootAssignment::default()
        });

    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let management = managed.management();
    let mut preflight_proofs = Vec::new();
    for root_id in ["music", "extra"] {
        let preflight = tokio::task::spawn_blocking({
            let management = management.clone();
            let proposed = proposed.clone();
            let expected_settings_revision = current.settings_revision.clone();
            let policy_rev = policy_rev.clone();
            let root_id = root_id.to_owned();
            move || {
                management.activation_preflight(
                    ActivationPreflightRequest {
                        root_id,
                        settings: proposed,
                        expected_settings_revision,
                        expected_policy_revision: policy_rev,
                        sample_size: Some(5),
                    },
                    "admin",
                )
            }
        })
        .await
        .expect("spawn_blocking preflight")
        .expect("preflight succeeds");
        assert_eq!(preflight.sampled_albums.len(), 1);
        assert!(matches!(
            preflight.sampled_albums[0].stratum,
            PreflightStratum::Standard
                | PreflightStratum::WithArtwork
                | PreflightStratum::MultiDisc
                | PreflightStratum::Compilation
                | PreflightStratum::Fill
        ));
        preflight_proofs.push(ActivationPreflightProof {
            root_id: preflight.root_id,
            preflight_token: preflight.preflight_token,
            proposed_settings_revision: preflight.proposed_settings_revision,
            profile_revision: preflight.profile_revision,
            naming_revision: preflight.naming_revision,
            root_policy_revision: preflight.root_policy_revision,
            expires_at: Some(preflight.expires_at),
        });
    }

    let confirmed = management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: Vec::new(),
                preflight_proofs,
                expected_settings_revision: current.settings_revision,
                confirmation: true,
                organize_existing: true,
            },
            "admin",
        )
        .expect("multi-root activation confirm");
    assert!(confirmed.organize_job_id.is_some());

    while management_step(&managed.library).await {}

    let music_path = managed.path(&tracks_music[0]);
    let music_rel = music_path
        .strip_prefix(&managed.music)
        .expect("under music")
        .to_string_lossy()
        .replace('\\', "/");
    assert!(
        music_rel.starts_with("MusicLayout/"),
        "music root must be organized with its Picard profile, got {music_rel}"
    );

    let (extra_root, extra_rel): (String, String) = managed
        .db()
        .query_row(
            "SELECT root_id, relative_path FROM local_tracks WHERE id = ?1",
            [&extra_track_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("extra track location");
    assert_eq!(extra_root, "extra");
    assert!(
        extra_rel.starts_with("ExtraLayout/"),
        "extra root must be organized with its assigned extra-profile, got {extra_rel}"
    );
    assert!(
        extra_dir.join(&extra_rel).exists(),
        "organized file must exist under extra root at {extra_rel}"
    );
}

/// Genre catalog audit counts exact albums across spelling variants and across
/// collapsed canonical buckets without double-counting, and unmatched (`local:`)
/// albums normalize existing file genres in Replace mode when `ExistingLocal` is
/// listed as a genre source without deferring ListenBrainz.
#[tokio::test]
async fn genre_catalog_exact_album_counts_and_local_album_normalization() {
    use droppedneedle_kernel::runtime_config::sections::{
        GenreAlias, GenreCasing, GenreMode, GenreSource, LibraryManagement,
    };
    use droppedneedle_library::management::models::{ItemFilter, Selection, SelectionKind};
    use droppedneedle_library::management::service::{ApplyRequest, Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::{TagEdit, TagField, read_fields, save_tags};

    let (_scratch, library, music) = bare_library("lib-genre-catalog-local").await;
    let t1 = plant(&music, "BandA/Album1/01 - One.flac", "management_full.flac");
    let t2 = plant(&music, "BandA/Album1/02 - Two.flac", "management_full.flac");
    save_tags(
        &t1,
        &[
            TagEdit::new(TagField::Title, vec!["One".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
            TagEdit::new(TagField::Genre, vec!["Pop Rock".to_owned()]),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
        ],
    )
    .expect("tag t1");
    save_tags(
        &t2,
        &[
            TagEdit::new(TagField::Title, vec!["Two".to_owned()]),
            TagEdit::new(TagField::TrackNumber, vec!["2".to_owned()]),
            TagEdit::new(
                TagField::Genre,
                vec!["pop rock".to_owned(), "Pop-Rock".to_owned()],
            ),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
        ],
    )
    .expect("tag t2");
    add_music_root(&library, &music).await;

    let track1 = library
        .scan_store
        .track_at("music", "BandA/Album1/01 - One.flac")
        .unwrap()
        .expect("t1 indexed");
    let album_id = library
        .scan_store
        .album_for_track(&track1)
        .unwrap()
        .expect("album");
    let external_identity_count: i64 = library
        .db
        .read_blocking("test.external_identity_count", |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM local_album_external_identities WHERE local_album_id = ?1",
                [&album_id],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .expect("external identity count");
    assert_eq!(
        external_identity_count, 0,
        "expected unmatched local album with no external identity"
    );
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");

    // Configure default profile with multi-target mapping + TitleCase + ExistingLocal + Listenbrainz.
    let mut settings = lm::initial_settings();
    let default_id = settings.default_profile_id.clone();
    for profile in &mut settings.profiles {
        if profile.id == default_id {
            profile.genres.enabled = true;
            profile.genres.mode = GenreMode::Replace;
            profile.genres.sources = vec![
                GenreSource::Musicbrainz,
                GenreSource::Listenbrainz,
                GenreSource::ExistingLocal,
            ];
            profile.genres.casing = GenreCasing::TitleCase;
            profile.genres.aliases = vec![GenreAlias {
                source: "Pop Rock".to_owned(),
                target: "Rock".to_owned(),
                targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
            }];
            profile.organization.rename_enabled = false;
            profile.organization.move_enabled = false;
            profile.metadata.enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = false;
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

    let management = Management::new(&library);
    let catalog = management
        .genre_catalog(None, Some("music"), None)
        .expect("genre catalog");
    // Both "Pop Rock" and "pop rock" live on the same album -> folded "pop rock" has 2 spellings, 1 album, 2 tracks.
    let pop_rock = catalog
        .items
        .iter()
        .find(|item| item.folded_name == "pop rock")
        .expect("pop rock catalog item");
    assert_eq!(pop_rock.variant_count, 2);
    assert_eq!(pop_rock.album_count, 1);
    assert_eq!(pop_rock.track_count, 2);
    assert_eq!(pop_rock.mapped_to, vec!["Rock", "Pop Rock"]);

    // Canonical bucket "Rock" receives both "pop rock" and "pop-rock" from the SAME album -> exact album_count == 1!
    let rock_bucket = catalog
        .canonical_buckets
        .iter()
        .find(|bucket| bucket.name == "Rock")
        .expect("Rock bucket");
    assert_eq!(rock_bucket.album_count, 1);
    assert_eq!(rock_bucket.source_count, 2);

    // Unmatched (`local:`) album normalizes its existing file genres without deferring ListenBrainz.
    let stored: LibraryManagement = library.settings.store().get().expect("settings");
    let preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_id.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(default_id),
                expected_settings_revision: lm::settings_revision(&stored),
                expected_policy_revision: library.core.policy_revision().expect("policy rev"),
                idempotency_key: Some("local-genre-norm".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview created");
    while management_step(&library).await {}

    let detail = management.detail(&preview.job_id).expect("preview detail");
    assert!(detail.ready_for_confirmation, "{:?}", detail.stale_reasons);
    let page = management
        .items(&preview.job_id, -1, 100, &ItemFilter::default())
        .expect("items page");
    assert_eq!(page.items.len(), 2);
    for item in &page.items {
        assert!(item.eligibility.writes(), "{:?}", item.facts.reason);
    }

    // Apply the preview and verify the FLAC tags on disk carry ["Rock", "Pop Rock"].
    management
        .apply(
            &preview.job_id,
            ApplyRequest {
                preview_token: preview.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "apply-local-genre-norm".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");
    while management_step(&library).await {}

    let tags_t1 = read_fields(track_file(&t1)).expect("t1 tags after");
    assert_eq!(
        tags_t1.get(&TagField::Genre).cloned().unwrap_or_default(),
        vec!["Rock".to_owned(), "Pop Rock".to_owned()]
    );
    let tags_t2 = read_fields(track_file(&t2)).expect("t2 tags after");
    assert_eq!(
        tags_t2.get(&TagField::Genre).cloned().unwrap_or_default(),
        vec!["Rock".to_owned(), "Pop Rock".to_owned()]
    );
}
