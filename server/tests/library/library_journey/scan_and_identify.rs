use super::helpers::*;

fn read_title(path: &Path) -> String {
    droppedneedle_library::tags::read::read_tag_only(
        track_file(path),
        droppedneedle_library::tags::AudioFormat::Flac,
    )
    .expect("tags read")
    .title
}

/// File the pending review an edition correction leaves when it drops an
/// album's editions (a merge that detaches conflicting editions): the
/// dropped editions are the candidates, keyed `group:release`.
/// Identification itself never files one; it always picks a best guess.
fn file_edition_review(store: &SqliteIdentifyStore, album_id: &str) -> String {
    use droppedneedle_library::identify::models::CandidateEvidence;
    let candidate = |group: &str, release: &str| CandidateEvidence {
        candidate_key: format!("{group}:{release}"),
        release_group_mbid: group.to_owned(),
        release_mbid: Some(release.to_owned()),
        album_title: "Album".to_owned(),
        album_artist_name: String::new(),
        track_evidence: Vec::new(),
        score: 0.0,
        reason_code: "EDITION_CLEARED_CONFLICT".to_owned(),
        distance: 0.0,
        penalties: Vec::new(),
        release_date: None,
        country: None,
        media_formats: Vec::new(),
        disambiguation: None,
        total_tracks: None,
    };
    let id = format!("rev-{album_id}");
    droppedneedle_library::test_support::file_review(
        store,
        &id,
        album_id,
        "EDITION_CLEARED_CONFLICT",
        vec![candidate("rg-1", REL_1), candidate("rg-2", REL_2)],
    )
    .unwrap();
    id
}

#[tokio::test]
async fn library_journey_scan_identify_review() {
    let rig = Rig::start("lib-organize").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];

    // Scripted providers tie two candidates for whatever album is asked
    // about.
    rig.identify.recall_from(ambiguous_from);

    // Plant two tracks in one album dir, then add the root.
    let music = app.config.root_app_dir.join("music");
    let file_a = plant(&music, "album-a/01.flac", "management_full.flac");
    let file_b = plant(&music, "album-a/02.flac", "management_full.flac");
    let title_a_before = read_title(&file_a);
    let title_b_before = read_title(&file_b);
    let bytes_before = snapshot_tree(&music);
    let first_scan = app.add_library_folder("music", &music).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/scan/runs/{first_scan}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["run"]["state"], json!("completed"));
    assert_eq!(
        body["run"]["counters"]["indexed_count"].as_i64(),
        Some(2),
        "exactly the two planted tracks index"
    );
    let track_a = rig
        .scan_store
        .track_at("music", "album-a/01.flac")
        .unwrap()
        .expect("track indexed");

    // Purity: the scan wrote zero media bytes.
    assert_eq!(snapshot_tree(&music), bytes_before);
    assert_eq!(read_title(&file_a), title_a_before);
    assert_eq!(read_title(&file_b), title_b_before);

    // Identification keys on the catalog album the reads API serves.
    let album_id = track_album(app, &headers, &track_a).await;
    let album_key = album_id.as_str();

    // The scan-enqueued job runs once. On a tie it still picks a best
    // guess (always pick) and files no review.
    rig.identified(album_key, 1).await;
    // Purity extends past identify: tag reads and probes wrote zero
    // media bytes too.
    assert_eq!(
        snapshot_tree(&music),
        bytes_before,
        "identify reads wrote files"
    );
    {
        assert!(
            rig.identify_store
                .album_identity(album_key)
                .unwrap()
                .is_some(),
            "identification picks a best guess"
        );
    }
    {
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/library/reviews?album_id={album_key}"),
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["items"].as_array().expect("reviews").is_empty());
    }
    // A correction that drops the album's editions leaves a review.
    file_edition_review(&rig.identify_store, album_key);
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/reviews?album_id={album_key}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reviews = body["items"].as_array().expect("reviews");
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["reason_code"], json!("EDITION_CLEARED_CONFLICT"));
    assert_eq!(
        reviews[0]["candidates"]
            .as_array()
            .expect("candidates")
            .len(),
        2
    );
    let review_id = reviews[0]["id"].as_str().expect("review id").to_owned();
    let revision = reviews[0]["row_revision"].clone();

    // A manual re-enqueue is accepted (job queued); it runs against an
    // empty recall, so it ends without touching the review.
    rig.identify.set_recall(RecallResult::default());
    rig.reidentify(album_key).await;
    rig.identified(album_key, 1).await;

    // Curator approval seals a manual identity and answers with it.
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/reviews/{review_id}/approve"),
            &headers,
            Some(json!({
                "candidate_key": format!("rg-1:{REL_1}"),
                "expected_revision": revision,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["review"]["state"], json!("approved"));
    assert_eq!(body["identity"]["release_mbid"], json!(REL_1));
    assert_eq!(body["identity"]["decision_source"], json!("manual"));
    rig.stop().await;
}

/// The settings page shows how safely each library folder can be written
/// to. Reading it never probes: a folder nothing has written to stays
/// "unknown" and untouched, and one whose probe found no safe method
/// reads "check". Only "Check again" probes, and it cleans up after
/// itself.
#[tokio::test]
async fn library_management_placement_read_never_probes() {
    let rig = Rig::start("lib-placement").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("music", &music).await;

    let placement = "/api/v3/settings/library-management/placement";
    let read = || async {
        let (status, body) = app.call("GET", placement, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let untouched = || std::fs::read_dir(&music).expect("music lists").count() == 0;

    assert_eq!(
        read().await,
        json!({"roots": [{"root_id": "music", "mode": "unknown"}]})
    );
    assert!(untouched(), "a read wrote into the library folder");

    let (status, body) = app
        .call("POST", &format!("{placement}/music/check"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["root_id"], "music");
    let mode = body["mode"].as_str().expect("mode").to_owned();
    assert!(matches!(mode.as_str(), "rename" | "link"), "{body}");
    assert_eq!(body["answered"], true, "{body}");
    assert_eq!(read().await["roots"][0]["mode"], mode.as_str());
    assert!(untouched(), "the probe left something behind");

    // A folder excluded in Library settings after the session opened is
    // no longer listed, and checking it writes nothing into it.
    let set_policy = |policy: &'static str| async move {
        let library = "/api/v3/settings/library";
        let (status, mut settings) = app.call("GET", library, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{settings}");
        let revision = settings["policy_revision"].clone();
        settings["library_roots"][0]["policy"] = json!(policy);
        let (status, body) = app
            .call(
                "PUT",
                library,
                &headers,
                Some(json!({"settings": settings, "expected_policy_revision": revision})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };
    let check = || async {
        app.call("POST", &format!("{placement}/music/check"), &headers, None)
            .await
    };
    set_policy("excluded").await;
    let (status, body) = check().await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(read().await, json!({"roots": []}));

    // Included again, it reads "unknown". A probe that cannot answer (its
    // folder holds someone else's file) keeps what was known and says so.
    set_policy("automatic").await;
    assert_eq!(read().await["roots"][0]["mode"], "unknown");
    assert!(untouched(), "an excluded folder was written to");
    let probe_dir = music.join(".droppedneedle-management-probe");
    std::fs::create_dir(&probe_dir).expect("probe folder planted");
    std::fs::write(probe_dir.join("stray"), b"x").expect("stray file planted");
    let (status, body) = check().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"root_id": "music", "mode": "unknown", "answered": false})
    );
    assert_eq!(read().await["roots"][0]["mode"], "unknown");
    assert!(
        probe_dir.join("stray").exists(),
        "the stray file was removed"
    );

    let (status, _) = app
        .call(
            "POST",
            &format!("{placement}/elsewhere/check"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.stop().await;
}

/// An artist whose files carry its MusicBrainz id keeps its row when a
/// managed run renames it in the tags: the credits, the album's artist,
/// a listener's favorite and plays and the MusicBrainz link stay on the
/// row, which takes the new name and sort name. A rescan with nothing new
/// changes no artist row; undoing the run gives the row its old name back.
#[tokio::test]
async fn an_artist_renamed_by_a_managed_run_keeps_its_row() {
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::save_tags;

    const ARTIST: &str = "10000000-0000-4000-8000-000000000005";
    let rig = Rig::start("lib-artist-rename").await;
    rig.identify.recall_from(|facts| {
        let mut recall = ambiguous_from(facts);
        let alfa = CreditedArtist {
            id: ARTIST.to_owned(),
            name: "Alfa".to_owned(),
            sort_name: Some("Alfa, The".to_owned()),
            join: String::new(),
            disambiguation: None,
        };
        for release in &mut recall.releases {
            release.artists = vec![alfa.clone()];
            for track in &mut release.tracks {
                track.artists = vec![alfa.clone()];
            }
        }
        recall
    });
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    for number in [1, 2] {
        let relative = format!("album/0{number}.flac");
        let file = plant(&music, &relative, "management_full.flac");
        let one = |value: &str| vec![value.to_owned()];
        let edits = vec![
            TagEdit::verbatim(TagField::Title, one(&format!("Song {number}"))),
            TagEdit::verbatim(TagField::TrackNumber, one(&number.to_string())),
            TagEdit::verbatim(TagField::Compilation, Vec::new()),
            TagEdit::verbatim(TagField::Artist, one("Alpha")),
            TagEdit::verbatim(TagField::Artists, one("Alpha")),
            TagEdit::verbatim(TagField::ArtistSort, Vec::new()),
            TagEdit::verbatim(TagField::AlbumArtist, one("Alpha")),
            TagEdit::verbatim(TagField::AlbumArtists, one("Alpha")),
            TagEdit::verbatim(TagField::AlbumArtistSort, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzArtistId, one(ARTIST)),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, one(ARTIST)),
            TagEdit::verbatim(
                TagField::MusicBrainzRecordingId,
                one(&format!("10000000-0000-4000-8000-00000000010{number}")),
            ),
            TagEdit::verbatim(
                TagField::MusicBrainzReleaseTrackId,
                one(&format!("10000000-0000-4000-8000-00000000020{number}")),
            ),
        ];
        save_tags(&file, &edits).expect("fixture tagged");
    }
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    rig.identified(&album, 1).await;
    rig.choose_first_edition(&album).await;
    rig.edition_settled(&album).await;

    let db = app.db();
    let text = |sql: &str| -> Vec<String> {
        let mut statement = db.prepare(sql).expect("query prepares");
        statement
            .query_map([], |row| row.get(0))
            .expect("query runs")
            .collect::<Result<_, _>>()
            .expect("rows read")
    };
    let rows_of_album = format!(
        "SELECT c.local_artist_id FROM local_track_artists c JOIN local_tracks t \
         ON t.id = c.local_track_id WHERE t.local_album_id = '{album}' \
         UNION ALL SELECT local_artist_id FROM local_album_artists WHERE local_album_id = '{album}' \
         UNION ALL SELECT album_artist_id FROM local_albums WHERE id = '{album}'"
    );
    let artist = text(&rows_of_album)[0].clone();
    assert_eq!(text(&rows_of_album), vec![artist.clone(); 4]);
    let user = text("SELECT id FROM auth_users WHERE role = 'admin'")[0].clone();
    // The app linked the artist from its files' id by now; v2's link of
    // the same id takes its place.
    app.seed(&format!(
        "INSERT OR REPLACE INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_at) \
         VALUES ('{artist}', 'musicbrainz', '{ARTIST}', 'legacy_import', 1); \
         INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('{user}', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('{user}', 'artist', '{artist}', 1); \
         INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
         artist_name, played_at) VALUES ('play-1', '{user}', '{artist}', 'Song 1', 'Alpha', \
         1767225600000);"
    ))
    .await;

    let (tags, job) = rig.write_edition_tags(&headers, &album).await;
    let written = read_fields(track_file(&music.join("album/02.flac"))).expect("fields read");
    assert_eq!(
        (
            &written[&TagField::Artists],
            &written[&TagField::ArtistSort]
        ),
        (&vec!["Alfa".to_owned()], &vec!["Alfa, The".to_owned()]),
        "the run renamed the artist in the tags"
    );
    app.scan_library().await;

    assert_eq!(text(&rows_of_album), vec![artist.clone(); 4]);
    let named = format!(
        "SELECT display_name || ' / ' || sort_name FROM local_artists WHERE id = '{artist}'"
    );
    assert_eq!(text(&named), ["Alfa / Alfa, The"]);
    assert_eq!(
        text(
            "SELECT item_id FROM catalog_user_favorites WHERE item_kind = 'artist' \
             UNION ALL SELECT local_artist_id FROM library_play_history"
        ),
        vec![artist.clone(); 2]
    );
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/artists/{artist}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["artist_mbid"], json!(ARTIST), "{body}");
    assert_eq!(
        text(&format!(
            "SELECT id FROM local_artists WHERE display_name = 'Alfa' \
             AND retired_into_artist_id IS NULL AND id <> '{artist}'"
        )),
        Vec::<String>::new()
    );

    let revisions = "SELECT group_concat(id || ':' || row_revision) FROM \
                     (SELECT id, row_revision FROM local_artists ORDER BY id)";
    let before = text(revisions);
    app.scan_library().await;
    assert_eq!(text(revisions), before, "a rescan with nothing new");

    undo_written(app, &headers, &tags, &job).await;
    app.scan_library().await;
    assert_eq!(text(&rows_of_album), vec![artist.clone(); 4]);
    assert_eq!(
        text(&format!(
            "SELECT display_name FROM local_artists WHERE id = '{artist}'"
        )),
        ["Alpha"]
    );
    rig.stop().await;
}

/// Only the person who made a managed change, or an admin, may undo it
/// through `manage/undo`: another trusted user is told it does not exist
/// and a plain user is refused outright. A Library Management run's change
/// is refused there and undone from History.
#[tokio::test]
async fn a_managed_change_is_undone_only_by_its_writer_or_an_admin() {
    use droppedneedle_kernel::runtime_config::sections::FilesystemWatcher;
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::publish::session::PreviewItemInput;
    use droppedneedle_library::tags::read_fields;

    let rig = Rig::start_hooked("lib-manage-undo-roles").await;
    rig.identify.recall_from(ambiguous_from);
    let app = &rig.app;
    // Keep the live filesystem watcher off so an inotify re-stat cannot race
    // back-to-back retag() and undo calls under load.
    app.state()
        .settings
        .service()
        .save(FilesystemWatcher {
            enabled: false,
            ..FilesystemWatcher::default()
        })
        .await
        .expect("watcher off");
    let admin_auth = app.login_admin().await;
    let admin = [("authorization", admin_auth.as_str())];
    let mut curators = Vec::new();
    for name in ["tris", "kit"] {
        let login = app.login_user(name).await;
        let (status, body) = app
            .call(
                "PUT",
                &format!("/api/v3/admin/users/{}/role", login.user_id),
                &admin,
                Some(json!({"role": "trusted"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        curators.push(login);
    }
    let tris = [("authorization", curators[0].authorization.as_str())];
    let kit = [("authorization", curators[1].authorization.as_str())];
    let molly = app.login_user("molly").await;
    let molly = [("authorization", molly.authorization.as_str())];

    let music = app.config.root_app_dir.join("music");
    let file = plant(&music, "album/01.flac", "management_full.flac");
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    rig.identified(&album, 1).await;
    rig.choose_first_edition(&album).await;
    rig.edition_settled(&album).await;
    // Each publish marks the root dirty and wakes the scan loop to refresh
    // the row; a scan landing between the next undo's seal and commit is an
    // intentional changed-under-bundle conflict, not what this test checks.
    rig.hold_scan().await;
    let before = read_fields(track_file(&file)).expect("fields read");

    // A retag of the file, applied as the first trusted user.
    let publishing = app.state().library_services.publishing.clone();
    let writer = curators[0].user_id.clone();
    let retag = || {
        let (publishing, album, writer) = (publishing.clone(), album.clone(), writer.clone());
        async move {
            tokio::task::spawn_blocking(move || {
                let sealed = publishing
                    .plan_preview(
                        PlanKind::SamePath,
                        &album,
                        vec![PreviewItemInput {
                            root_id: "music".to_owned(),
                            rel_path: "album/01.flac".to_owned(),
                            dest_rel: None,
                            managed_updates: [("title".to_owned(), vec!["Theirs".to_owned()])]
                                .into(),
                        }],
                    )
                    .expect("preview seals");
                publishing
                    .apply_preview(&sealed.token, Some(&writer))
                    .expect("apply publishes")
                    .bundle_id
            })
            .await
            .expect("retag joins")
        }
    };

    async fn call(app: &TestApp, headers: &[(&str, &str)], bundle: &str) -> (StatusCode, Value) {
        let body = json!({"bundle_id": bundle});
        app.call("POST", "/api/v3/library/manage/undo", headers, Some(body))
            .await
    }

    let bundle = retag().await;
    assert_ne!(read_fields(track_file(&file)).expect("fields read"), before);
    let (status, body) = call(app, &kit, &bundle).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(app, &molly, &bundle).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = call(app, &tris, &bundle).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(read_fields(track_file(&file)).expect("fields read"), before);

    // An admin may undo the trusted user's change.
    let bundle = retag().await;
    let (status, body) = call(app, &admin, &bundle).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(read_fields(track_file(&file)).expect("fields read"), before);

    // A Library Management run's change is undone from History, never here.
    let (_, job) = rig.write_edition_tags(&admin, &album).await;
    let bundle: String = app
        .db()
        .query_row(
            "SELECT bundle_id FROM library_operation_work \
             WHERE job_id = ?1 AND bundle_id IS NOT NULL",
            [&job],
            |row| row.get(0),
        )
        .expect("the run's bundle");
    let written = read_fields(track_file(&file)).expect("fields read");
    let (status, body) = call(app, &kit, &bundle).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(app, &admin, &bundle).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "UNDO_RUN_FROM_HISTORY", "{body}");
    assert_eq!(
        body["error"]["details"]["action"], "Undo this run from History.",
        "{body}"
    );
    assert_eq!(
        read_fields(track_file(&file)).expect("fields read"),
        written
    );
    rig.stop().await;
}

/// A management run with every media server switched on asks each one to
/// rescan through the jobs table, a little after the run: Jellyfin signed
/// with the MediaBrowser header, Plex on each music section with its token,
/// Navidrome through `startScan`. A run and its undo, ending close
/// together, share one rescan per server, and both runs' pages show it.
#[tokio::test]
async fn a_management_run_asks_each_media_server_to_rescan_once() {
    use droppedneedle_kernel::runtime_config::Secret;
    use droppedneedle_kernel::runtime_config::secret_sections::{
        JellyfinConnection, NavidromeConnection, PlexConnection,
    };
    use droppedneedle_testkit::remotes::{
        JELLYFIN_KEY, NAVIDROME_USER, PLEX_TOKEN, RecordedCalls, serve_jellyfin, serve_navidrome,
        serve_plex,
    };

    let rig = Rig::start_hooked("lib-media-rescan").await;
    rig.identify.recall_from(ambiguous_from);
    let app = &rig.app;
    let auth = app.login_admin().await;
    let admin = [("authorization", auth.as_str())];
    let (jellyfin, plex, navidrome) = (
        serve_jellyfin().await.expect("mock Jellyfin starts"),
        serve_plex().await.expect("mock Plex starts"),
        serve_navidrome().await.expect("mock Navidrome starts"),
    );
    let store = app.state().library_services.setup.settings.store().clone();
    store
        .save_secret_blocking(JellyfinConnection {
            jellyfin_url: jellyfin.base_url.clone(),
            api_key: Secret::new(JELLYFIN_KEY),
            enabled: true,
            ..JellyfinConnection::default()
        })
        .expect("Jellyfin saves");
    store
        .save_secret_blocking(PlexConnection {
            plex_url: plex.base_url.clone(),
            plex_token: Secret::new(PLEX_TOKEN),
            enabled: true,
            ..PlexConnection::default()
        })
        .expect("Plex saves");
    store
        .save_secret_blocking(NavidromeConnection {
            navidrome_url: navidrome.base_url.clone(),
            username: NAVIDROME_USER.to_owned(),
            password: Secret::new("nd-password"),
            enabled: true,
            ..NavidromeConnection::default()
        })
        .expect("Navidrome saves");
    let page = "/api/v3/settings/library-management";
    let (status, saved) = app.call("GET", page, &admin, None).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    settings
        .as_object_mut()
        .expect("settings")
        .remove("settings_revision");
    settings["external_refresh"] = json!({
        "enabled": true, "jellyfin_enabled": true, "plex_enabled": true, "navidrome_enabled": true,
    });
    for profile in settings["profiles"].as_array_mut().expect("profiles") {
        profile["notification"]["refresh_external_servers"] = json!(true);
    }
    let (status, body) = app
        .call(
            "PUT",
            page,
            &admin,
            Some(json!({
                "settings": settings,
                "expected_settings_revision": saved["settings_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let music = app.config.root_app_dir.join("music");
    plant(&music, "album/01.flac", "management_full.flac");
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    rig.identified(&album, 1).await;
    rig.choose_first_edition(&album).await;
    rig.edition_settled(&album).await;

    // A run and its undo, both ended before the rescan is due.
    let (tags, job) = rig.write_edition_tags(&admin, &album).await;
    undo_written(app, &admin, &tags, &job).await;
    let scans = |calls: &RecordedCalls| {
        calls
            .navidrome_queries
            .iter()
            .filter(|(endpoint, _)| endpoint == "startScan")
            .count()
    };
    assert_eq!(jellyfin.recorder.snapshot().jellyfin_refreshes, 0);
    assert!(plex.recorder.snapshot().plex_refreshes.is_empty());
    assert_eq!(scans(&navidrome.recorder.snapshot()), 0);

    let jobs = app.state().jobs.scripted().expect("test hooks are on");
    jobs.clock().advance(60 * 60 * 1000);
    app.state().jobs.queue().wake();
    let run = format!("/api/v3/library/management/previews/{job}");
    let shown = app
        .until("every server's rescan is done", || {
            let (run, admin) = (&run, &admin);
            async move {
                let (status, body) = app.call("GET", run, admin, None).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                let refreshes = body["external_refreshes"].as_array()?.clone();
                (refreshes.len() == 3 && refreshes.iter().all(|refresh| refresh["state"] == "done"))
                    .then_some(refreshes)
            }
        })
        .await;
    let targets: Vec<&str> = shown
        .iter()
        .map(|refresh| refresh["target"].as_str().expect("target"))
        .collect();
    assert_eq!(targets, ["jellyfin", "plex", "navidrome"]);
    assert_eq!(jellyfin.recorder.snapshot().jellyfin_refreshes, 1);
    assert_eq!(plex.recorder.snapshot().plex_refreshes, ["1", "2"]);
    assert_eq!(scans(&navidrome.recorder.snapshot()), 1);
    rig.stop().await;
}

/// Plan the undo of a written tag write as `headers`, apply it, and wait
/// until the files are back.
async fn undo_written(app: &TestApp, headers: &[(&str, &str)], tags: &str, job: &str) {
    let uri = format!("{tags}/{job}");
    let written = settled_tag_write(app, headers, &uri).await;
    let (status, body) = app
        .call(
            "POST",
            &format!("{uri}/undo"),
            headers,
            Some(json!({
                "expected_row_revision": written["row_revision"],
                "idempotency_key": format!("undo-{job}"),
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let undo = format!("{tags}/{}", body["job_id"].as_str().expect("undo job"));
    let planned = settled_tag_write(app, headers, &undo).await;
    assert_eq!(planned["undo"], json!(true), "{planned}");
    assert!(
        planned["files"]
            .as_array()
            .expect("files")
            .iter()
            .all(|file| file["blocked"].is_null()),
        "{planned}"
    );
    write_planned(app, headers, &undo, &body["preview_token"]).await;
}

/// "Write tags" on the edition sheet, by a trusted user in a folder the
/// app does not write by itself: the preview lists what changes, and the
/// write puts in what the folder's profile writes (its tagging script, the
/// folder's own override, a file's saved override) without renaming
/// anything, though the profile renames. The writer's undo puts every tag
/// back and leaves no record a wider preview would read as a change made
/// outside the app. Another trusted user is told none of it exists; an
/// admin reaches all of it but applies only their own. A held album, a custom edition and an album
/// still being placed are refused before any job is made.
#[tokio::test]
async fn an_editions_tags_are_written_as_the_folders_profile_says() {
    use droppedneedle_library::management::settings::EVERYTHING_PROFILE_ID as PICARD;
    use droppedneedle_library::tags::save::read_document;
    use droppedneedle_library::tags::{TagField, read_fields};
    const SCRIPT: &str = "33333333-3333-4333-8333-333333333333";

    let rig = Rig::start("lib-edition-tags").await;
    let app = &rig.app;
    let admin_auth = app.login_admin().await;
    let admin = [("authorization", admin_auth.as_str())];
    let mut curators = Vec::new();
    for name in ["tris", "kit"] {
        let login = app.login_user(name).await;
        let (status, body) = app
            .call(
                "PUT",
                &format!("/api/v3/admin/users/{}/role", login.user_id),
                &admin,
                Some(json!({"role": "trusted"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        curators.push(login.authorization);
    }
    let tris = [("authorization", curators[0].as_str())];
    let kit = [("authorization", curators[1].as_str())];
    let music = app.config.root_app_dir.join("music");
    let (album, fit) = identified_album(&rig, &music, "album-e").await;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let tags = format!("{edition}/tags");
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &tris,
            Some(json!({
                "release_mbid": fit.id,
                "expected_identity_revision": edition_revision(app, &tris, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.edition_settled(&album).await;
    let files = [music.join("album-e/01.flac"), music.join("album-e/02.flac")];
    let originals: Vec<String> = files.iter().map(|file| file_sha256(file)).collect();
    // Every tag frame and picture of each file, as the file holds them.
    let tags_now = || {
        files
            .iter()
            .map(|file| {
                let document = read_document(track_file(file)).expect("tags read");
                let pictures: Vec<Vec<u8>> = document
                    .pictures
                    .iter()
                    .map(|picture| picture.data.clone())
                    .collect();
                (document.native, pictures)
            })
            .collect::<Vec<_>>()
    };
    let original_tags = tags_now();
    let db = app.db();
    let track = rig
        .scan_store
        .track_at("music", "album-e/01.flac")
        .unwrap()
        .expect("track indexed");

    // The profile renames and has its tags off; the folder turns them on
    // and runs a script; one file keeps a title saved for it.
    let page = "/api/v3/settings/library-management";
    let (status, saved) = app.call("GET", page, &admin, None).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    settings
        .as_object_mut()
        .expect("settings")
        .remove("settings_revision");
    settings["tagging_scripts"]
        .as_array_mut()
        .expect("scripts")
        .push(json!({
            "id": SCRIPT,
            "name": "Comment",
            "source": "set comment = \"Tagged by the folder\"",
        }));
    for profile in settings["profiles"].as_array_mut().expect("profiles") {
        if profile["id"] == json!(PICARD) {
            assert_eq!(profile["organization"]["rename_enabled"], json!(true));
            profile["metadata"]["enabled"] = json!(false);
            profile["metadata"]["tagging_script_ids"] = json!([SCRIPT]);
        }
    }
    settings["root_assignments"] = json!([{
        "root_id": "music",
        "profile_id": PICARD,
        "enabled": false,
        "overrides": {"metadata_enabled": true},
    }]);
    let (status, body) = app
        .call(
            "PUT",
            page,
            &admin,
            Some(json!({
                "settings": settings,
                "expected_settings_revision": saved["settings_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.seed_with(
        "INSERT INTO library_management_overrides (id, subject_kind, local_track_id, \
         field_name, value_json, mode, subject_revision, created_at, updated_at) \
         VALUES ('ov-title', 'track', ?1, 'title', '\"Kept Title\"', 'replace', 1, 1, 1)",
        [&track],
    )
    .await;

    // Refused with a reason, and no job made: a stale revision, a held
    // album, one still being placed, and a custom edition.
    let jobs = || -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM library_operation_jobs WHERE kind = 'library_management'",
            [],
            |row| row.get(0),
        )
        .expect("jobs counted")
    };
    let made = jobs();
    let ask =
        |revision: &Value| json!({"release_mbid": fit.id, "expected_identity_revision": revision});
    let refused = |body: Value| {
        let (tags, tris) = (&tags, &tris);
        async move {
            let (status, answer) = app.call("POST", tags, tris, Some(body)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{answer}");
            answer["error"]["code"].clone()
        }
    };
    let revision = edition_status(app, &tris, &edition).await["identity_revision"].clone();
    assert_eq!(refused(ask(&json!(999))).await, json!("STALE_REVISION"));
    app.seed_with(EXCLUDE_BY_HAND, [&album]).await;
    assert_eq!(refused(ask(&revision)).await, json!("EDITION_TAGS_HELD"));
    app.seed_with(
        "DELETE FROM library_management_exclusions WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    app.seed_with(
        "INSERT INTO library_edition_remap_queue \
         (local_album_id, release_mbid, queued_at, attempts, not_before_at, origin) \
         VALUES (?1, ?2, 0, 0, 1e15, 'album_pin')",
        rusqlite::params![album, fit.id],
    )
    .await;
    assert_eq!(
        refused(ask(&revision)).await,
        json!("EDITION_REMAP_PENDING")
    );
    app.seed_with(
        "DELETE FROM library_edition_remap_queue WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/custom"),
            &admin,
            Some(ask(&revision)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        refused(ask(&body["identity_revision"])).await,
        json!("EDITION_TAGS_CUSTOM")
    );
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &admin,
            Some(
                json!({"expected_identity_revision": edition_revision(app, &admin, &album).await}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(jobs(), made, "no job for a refusal");
    let revision = body["identity_revision"].clone();

    // The preview lists the changes; nothing is written yet.
    let (status, queued) = app.call("POST", &tags, &tris, Some(ask(&revision))).await;
    assert_eq!(status, StatusCode::OK, "{queued}");
    let job = queued["job_id"].as_str().expect("job id").to_owned();
    let uri = format!("{tags}/{job}");
    let planned = settled_tag_write(app, &tris, &uri).await;
    assert_eq!(planned["step"], json!("ready"), "{planned}");
    let first = planned["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|file| file["path"] == json!("album-e/01.flac"))
        .unwrap_or_else(|| panic!("the first file is planned: {planned}"))
        .clone();
    let change = |field: &str| {
        first["changes"]
            .as_array()
            .expect("changes")
            .iter()
            .find(|change| change["field"] == json!(field))
            .map(|change| change["to"].clone())
    };
    assert_eq!(change("title"), Some(json!("Kept Title")), "{first}");
    assert_eq!(
        change("comment"),
        Some(json!("Tagged by the folder")),
        "{first}"
    );
    let unchanged: Vec<String> = files.iter().map(|file| file_sha256(file)).collect();
    assert_eq!(unchanged, originals, "nothing is written by a preview");

    // Another trusted user is told it does not exist; an admin reads it.
    let (status, body) = app.call("GET", &uri, &kit, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = app
        .call(
            "POST",
            &format!("{uri}/apply"),
            &kit,
            Some(json!({
                "preview_token": queued["preview_token"],
                "expected_row_revision": planned["row_revision"],
                "idempotency_key": "kit-apply",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = app.call("GET", &uri, &admin, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The write holds the profile's fields; no file is renamed or moved.
    write_planned(app, &tris, &uri, &queued["preview_token"]).await;
    let fields = read_fields(track_file(&files[0])).expect("fields read");
    assert_eq!(fields[&TagField::Title], vec!["Kept Title".to_owned()]);
    assert_eq!(
        fields[&TagField::Comment],
        vec!["Tagged by the folder".to_owned()]
    );
    assert_eq!(
        fields[&TagField::MusicBrainzReleaseId],
        vec![fit.id.clone()]
    );
    let mut names: Vec<String> = std::fs::read_dir(music.join("album-e"))
        .expect("album folder reads")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["01.flac", "02.flac"], "nothing renamed or moved");
    assert_ne!(file_sha256(&files[0]), originals[0]);

    let (status, body) = app
        .call(
            "POST",
            &format!("{uri}/undo"),
            &kit,
            Some(json!({"expected_row_revision": 0, "idempotency_key": "kit-undo"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    undo_written(app, &tris, &tags, &job).await;
    assert_eq!(
        tags_now(),
        original_tags,
        "the writer's undo puts every tag back"
    );

    // Only the writer applies their write: an admin holding its token is
    // refused, though an admin can undo it.
    let (status, queued) = app.call("POST", &tags, &tris, Some(ask(&revision))).await;
    assert_eq!(status, StatusCode::OK, "{queued}");
    let job = queued["job_id"].as_str().expect("job id").to_owned();
    let uri = format!("{tags}/{job}");
    let planned = settled_tag_write(app, &admin, &uri).await;
    let (status, body) = app
        .call(
            "POST",
            &format!("{uri}/apply"),
            &admin,
            Some(json!({
                "preview_token": queued["preview_token"],
                "expected_row_revision": planned["row_revision"],
                "idempotency_key": "apply-as-admin",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("PREVIEW_TOKEN_INVALID"));
    write_planned(app, &tris, &uri, &queued["preview_token"]).await;
    assert_ne!(file_sha256(&files[0]), originals[0]);
    undo_written(app, &admin, &tags, &job).await;
    assert_eq!(
        tags_now(),
        original_tags,
        "the admin's undo puts every tag back"
    );

    // A preview of this album and another does not read the undone write
    // as a change made outside the app.
    rig.identify.recall_from(ambiguous_from);
    plant(&music, "other/01.flac", "management_full.flac");
    app.scan_library().await;
    app.until("identification settles", || {
        let db = &db;
        async move {
            let open: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM library_identify_jobs \
                     WHERE state IN ('queued', 'running')",
                    [],
                    |row| row.get(0),
                )
                .expect("identify queue reads");
            (open == 0).then_some(())
        }
    })
    .await;
    let other_track = rig
        .scan_store
        .track_at("music", "other/01.flac")
        .unwrap()
        .expect("track indexed");
    let other = rig
        .scan_store
        .album_for_track(&other_track)
        .unwrap()
        .expect("album");
    assert_ne!(other, album);
    let (status, management) = app.call("GET", page, &admin, None).await;
    assert_eq!(status, StatusCode::OK, "{management}");
    let (status, library) = app
        .call("GET", "/api/v3/settings/library", &admin, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{library}");
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/management/previews",
            &admin,
            Some(json!({
                "selection": {"kind": "albums", "ids": [album, other]},
                "profile_id": PICARD,
                "expected_settings_revision": management["settings_revision"],
                "expected_policy_revision": library["policy_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview = format!(
        "/api/v3/library/management/previews/{}",
        body["job_id"].as_str().expect("job id")
    );
    app.until("the wide preview is planned", || {
        let (preview, admin) = (&preview, &admin);
        async move {
            let (status, body) = app.call("GET", preview, admin, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (body["phase"] == json!("ready")).then_some(())
        }
    })
    .await;
    let (status, body) = app
        .call(
            "GET",
            &format!("{preview}/items?album_id={album}"),
            &admin,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{body}");
    for item in items {
        assert_ne!(item["reason_code"], json!("CHANGED_OUTSIDE"), "{item}");
    }
    rig.stop().await;
}

/// A tagging script reads what it is allowed to: `primary_genre` keeps
/// the file's genre rather than clearing it, `custom.MOOD` is the file's
/// own mood tag, and `publisher` writes the label, except on a file whose
/// label a person saved.
#[tokio::test]
async fn a_tagging_script_reads_the_files_values_and_writes_the_label() {
    use droppedneedle_library::management::settings::TAG_FILES_ONLY_PROFILE_ID as PICARD;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::save_tags;

    let rig = Rig::start("lib-script-reads").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let admin = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let file = plant(&music, "album-r/01.flac", "flac_full_01.flac");
    let other = plant(&music, "album-r/02.flac", "flac_full_02.flac");
    save_tags(
        &file,
        &[TagEdit::native("vorbis:MOOD", vec!["Restless".to_owned()])],
    )
    .expect("the mood is set");
    rig.recall_tagged();
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-r/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let fit = tagged_release(&rig.identify_store, &album);
    rig.identified(&album, 1).await;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &admin,
            Some(json!({
                "release_mbid": fit.id,
                "expected_identity_revision": edition_revision(app, &admin, &album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.edition_settled(&album).await;

    let page = "/api/v3/settings/library-management";
    let (status, saved) = app.call("GET", page, &admin, None).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    settings
        .as_object_mut()
        .expect("settings")
        .remove("settings_revision");
    settings["tagging_scripts"]
        .as_array_mut()
        .expect("scripts")
        .push(json!({
            "id": "44444444-4444-4444-8444-444444444444",
            "name": "Reads",
            "source": "set genre = primary_genre\nset comment = custom.MOOD\nset publisher = \"Indie Label\"",
        }));
    for profile in settings["profiles"].as_array_mut().expect("profiles") {
        if profile["id"] == json!(PICARD) {
            profile["metadata"]["enabled"] = json!(false);
            profile["metadata"]["tagging_script_ids"] =
                json!(["44444444-4444-4444-8444-444444444444"]);
        }
    }
    settings["root_assignments"] = json!([{
        "root_id": "music",
        "profile_id": PICARD,
        "enabled": false,
        "overrides": {"metadata_enabled": true},
    }]);
    let (status, body) = app
        .call(
            "PUT",
            page,
            &admin,
            Some(json!({
                "settings": settings,
                "expected_settings_revision": saved["settings_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    app.seed_with(
        "INSERT INTO library_management_overrides (id, subject_kind, local_track_id, \
         field_name, value_json, mode, subject_revision, created_at, updated_at) \
         VALUES ('ov-label', 'track', ?1, 'label', '\"Kept Label\"', 'replace', 1, 1, 1)",
        [&track],
    )
    .await;

    let revision = edition_status(app, &admin, &edition).await["identity_revision"].clone();
    let tags = format!("{edition}/tags");
    let ask = json!({"release_mbid": fit.id, "expected_identity_revision": revision});
    let (status, queued) = app.call("POST", &tags, &admin, Some(ask)).await;
    assert_eq!(status, StatusCode::OK, "{queued}");
    let job = queued["job_id"].as_str().expect("job id");
    let uri = format!("{tags}/{job}");
    let planned = settled_tag_write(app, &admin, &uri).await;
    assert_eq!(planned["step"], json!("ready"), "{planned}");
    write_planned(app, &admin, &uri, &queued["preview_token"]).await;

    // No source names a genre, so the file keeps its own as written.
    let fields = read_fields(track_file(&file)).expect("fields read");
    assert_eq!(
        fields.get(&TagField::Genre),
        Some(&vec!["Alternative Rock".to_owned()])
    );
    assert_eq!(
        fields.get(&TagField::Comment),
        Some(&vec!["Restless".to_owned()])
    );
    assert_eq!(
        fields.get(&TagField::Label),
        Some(&vec!["Kept Label".to_owned()])
    );
    let fields = read_fields(track_file(&other)).expect("fields read");
    assert_eq!(
        fields.get(&TagField::Label),
        Some(&vec!["Indie Label".to_owned()])
    );
    rig.stop().await;
}

/// A tag write asked for one edition writes nothing when another edition
/// is chosen before the worker plans it: planning finds the album's
/// identity moved on and blocks every file.
#[tokio::test]
async fn an_edition_tag_write_planned_after_another_choice_writes_nothing() {
    use crate::common::auth::test_principal;
    use droppedneedle_auth::Role;
    use droppedneedle_auth::session::store::SessionKind;
    use droppedneedle_library::management::models::ItemFilter;
    use droppedneedle_library::management::service::ApplyRequest;

    let managed = ManagedLibrary::start("lib-edition-tags-pin", |_| {}).await;
    let (album, tracks) = managed.add_album("pinned", 1).await;
    let file = managed.path(&tracks[0]);
    let before = file_sha256(&file);
    let identity = managed
        .library
        .identify_store
        .album_identity(&album)
        .expect("identity reads")
        .expect("identity");
    let release = identity.release_mbid.clone().expect("an edition");
    let other = if release == REL_1 { REL_2 } else { REL_1 };
    let management = managed.management();
    let handle = management
        .create_edition_tags(
            &album,
            &release,
            i64::try_from(identity.row_revision).expect("revision"),
            &test_principal("admin", Role::Admin, "session-1", SessionKind::Standard),
        )
        .expect("tag write queued");
    crate::common::library::operations(&managed.library)
        .choose_edition(
            &album,
            other,
            shown_revision(&managed.library, &album),
            Some("admin"),
            false,
        )
        .await
        .expect("another edition chosen");

    assert!(management_step(&managed.library).await, "planning runs");
    let page = management
        .items(&handle.job_id, -1, 100, &ItemFilter::default())
        .expect("items page");
    assert!(!page.items.is_empty());
    for item in &page.items {
        assert_eq!(
            item.facts
                .reason
                .as_ref()
                .map(|reason| reason.code.as_str()),
            Some("EDITION_CHANGED"),
            "{item:?}"
        );
    }
    let detail = management.detail(&handle.job_id).expect("detail");
    let applied = management.apply(
        &handle.job_id,
        ApplyRequest {
            preview_token: handle.preview_token,
            expected_row_revision: detail.job.row_revision,
            idempotency_key: "apply-pinned".to_owned(),
            confirmation: true,
            selection: None,
        },
        "admin",
    );
    assert!(applied.is_err(), "nothing can be written");
    while management_step(&managed.library).await {}
    assert_eq!(file_sha256(&file), before, "the file is as it was");
}

/// When a person's edition choice answers, the album's artist proofs and
/// links are already written, with no sweep and no identification run.
#[tokio::test]
async fn an_edition_choice_links_its_artists_before_it_answers() {
    use rusqlite::OptionalExtension as _;
    const ARTIST: &str = "dddddddd-0000-4000-8000-00000000000d";
    let (scratch, library, music) = bare_library("lib-choice-links").await;
    plant(&music, "a/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    rescan(&library).await;
    let track = library
        .scan_store
        .track_at("music", "a/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let mut recall = ambiguous_recall(&library.identify_store, &album);
    for release in &mut recall.releases {
        release.artists[0].id = ARTIST.to_owned();
    }
    scratch.identify.set_recall(recall);

    crate::common::library::operations(&library)
        .choose_edition(
            &album,
            REL_1,
            shown_revision(&library, &album),
            Some("admin"),
            false,
        )
        .await
        .expect("edition chosen");

    let db = droppedneedle_kernel::db::open_connection(&scratch.join("app.db")).expect("db opens");
    let credited: String = db
        .query_row(
            "SELECT local_artist_id FROM local_album_artists WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("album credit");
    let proven: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_artist_credit_proofs \
             WHERE subject_kind = 'album' AND subject_id = ?1 AND artist_mbid = ?2",
            [&album, ARTIST],
            |row| row.get(0),
        )
        .expect("proofs read");
    assert_eq!(proven, 1, "the album credit is proven");
    let link: Option<String> = db
        .query_row(
            "SELECT provider_artist_id FROM local_artist_external_identities \
             WHERE local_artist_id = ?1 AND provider = 'musicbrainz'",
            [&credited],
            |row| row.get(0),
        )
        .optional()
        .expect("link reads");
    assert_eq!(link.as_deref(), Some(ARTIST), "the album artist is linked");
}

/// Library roots live in the settings, so a restart comes back with the
/// same roots under the same ids, and the next scan finds nothing new.
#[tokio::test]
async fn library_roots_survive_a_restart() {
    let rig = Rig::start("lib-restart").await;
    let music = rig.app.config.root_app_dir.join("music");
    plant(&music, "album/01.flac", "flac_full_01.flac");
    rig.app.add_library_folder("music", &music).await;

    let rig = rig.restart().await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let roots = || async {
        let (status, body) = app
            .call_through_busy("GET", "/api/v3/settings/library", &headers, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["enabled"], json!(true));
        body["library_roots"].as_array().expect("roots").clone()
    };
    let saved = roots().await;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["id"], json!("music"));
    assert_eq!(saved[0]["path"], json!(music.to_string_lossy()));
    // The same directory is already a root; one inside it cannot become a
    // second root.
    let add = |path: PathBuf| async move {
        let (status, mut settings) = app
            .call_through_busy("GET", "/api/v3/settings/library", &headers, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{settings}");
        let revision = settings["policy_revision"].clone();
        settings["library_roots"]
            .as_array_mut()
            .expect("roots")
            .push(json!({"id": "inside", "path": path.to_string_lossy(), "label": "inside"}));
        app.call_through_busy(
            "PUT",
            "/api/v3/settings/library",
            &headers,
            Some(json!({"settings": settings, "expected_policy_revision": revision})),
        )
        .await
    };
    let (status, body) = add(music.join("album")).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "overlapping root refused: {body}"
    );
    assert_eq!(roots().await, saved);
    let run = app.scan_library().await;
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/scan/runs/{run}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["run"]["counters"]["new_count"], json!(0), "{body}");
    assert_eq!(
        body["run"]["counters"]["unchanged_count"],
        json!(1),
        "{body}"
    );
    rig.stop().await;
}

/// Scan controls and the activity feed through the HTTP API: the policy
/// guard, scan kinds, history, estimates, and the identification card. The
/// app scans as soon as it is asked, so a run is never caught waiting. It
/// clears a finished run's file list on its next pass and keeps the list
/// of files the run could not read.
#[tokio::test]
async fn library_journey_scan_controls_and_activity() {
    let rig = Rig::start("lib-controls").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-a/01.flac", "management_full.flac");
    plant(&music, "album-a/02.flac", "management_full.flac");
    // Not audio at all: its tags cannot be read.
    std::fs::write(music.join("album-a/03.flac"), b"not a flac file").expect("junk file");
    let post = |uri: String, body: Value| async move {
        app.call("POST", &uri, &headers, Some(body)).await
    };
    let get = |uri: String| async move { app.call("GET", &uri, &headers, None).await };

    // Identification is held before there is anything to identify, so
    // what the scans queue is still waiting when the journey looks.
    rig.hold_identification().await;
    let first_scan = app.add_library_folder("music", &music).await;
    // The revision the settings page shows is the one requests carry.
    let (status, body) = get("/api/v3/settings/library".into()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let revision = body["policy_revision"]
        .as_str()
        .expect("policy revision")
        .to_owned();

    // Stale settings and unknown scopes are refused before anything queues.
    let (status, _) = post(
        "/api/v3/library/scan/runs".into(),
        json!({"kind": "rescan_files", "expected_policy_revision": "stale"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = post(
        "/api/v3/library/scan/runs".into(),
        json!({"scope_ids": ["gone"], "expected_policy_revision": revision}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A requested run is accepted and runs.
    let (status, body) = post(
        "/api/v3/library/scan/runs".into(),
        json!({"kind": "incremental", "expected_policy_revision": revision}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let queued_id = body["run_id"].as_str().expect("run id").to_owned();
    app.scan_ended(&queued_id).await;
    let (status, body) = get("/api/v3/library/scan/runs/current".into()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["queued"], Value::Null, "{body}");

    // A full rescan runs to the end and lands in history.
    let (status, body) = post(
        "/api/v3/library/scan/runs".into(),
        json!({"kind": "rescan_files", "scope_ids": ["music"], "expected_policy_revision": revision}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run_id = body["run_id"].as_str().expect("run id").to_owned();
    app.scan_ended(&run_id).await;
    let (status, body) = get("/api/v3/library/scan/runs/history?limit=1".into()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["id"], json!(run_id));
    assert_eq!(body["items"][0]["kind"], json!("rescan_files"));
    assert_eq!(body["items"][0]["state"], json!("completed"));
    let cursor = body["next_cursor"].as_str().expect("older page").to_owned();
    let (status, body) = get(format!(
        "/api/v3/library/scan/runs/history?limit=1&cursor={cursor}"
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["id"], json!(queued_id));
    // Paging, as every paged list does it: only a cursor the list handed
    // out reads, a limit out of range is clamped, and the last page has no
    // cursor.
    let hand_made = format!("cursor=1.5:{run_id}");
    for (query, status, has_next) in [
        ("cursor=not-a-cursor", StatusCode::BAD_REQUEST, None),
        (hand_made.as_str(), StatusCode::BAD_REQUEST, None),
        ("limit=0", StatusCode::OK, Some(true)),
        ("limit=100000", StatusCode::OK, Some(false)),
    ] {
        let (got, body) = get(format!("/api/v3/library/scan/runs/history?{query}")).await;
        assert_eq!(got, status, "{query}: {body}");
        if status == StatusCode::BAD_REQUEST {
            assert_eq!(body["error"]["code"], json!("INVALID_INPUT"), "{query}");
            continue;
        }
        let items = body["items"].as_array().expect("items");
        assert_eq!(items.len() == 1, has_next == Some(true), "{query}: {body}");
        assert_eq!(
            body["next_cursor"].is_string(),
            has_next == Some(true),
            "{query}: {body}"
        );
    }
    // The folder's first scan could not read one file.
    let (status, body) = get(format!("/api/v3/library/scan/runs/{first_scan}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["run"]["counters"]["errored_count"], json!(1), "{body}");
    // Once the app has cleared the rescan's working file list, the file
    // it could not read is still listed with its code, a plain reason and
    // an action.
    app.until("the finished scan's file list is cleared", || async {
        let left: i64 = app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM library_scan_inventory WHERE run_id = ?1",
                [&run_id],
                |row| row.get(0),
            )
            .expect("inventory counts");
        (left == 0).then_some(())
    })
    .await;
    let (status, body) = get(format!("/api/v3/library/scan/runs/{run_id}/failures")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let failures = body["items"].as_array().expect("failures");
    assert_eq!(failures.len(), 1, "{body}");
    assert_eq!(failures[0]["relative_path"], json!("album-a/03.flac"));
    assert_eq!(failures[0]["failure_code"], json!("TAG_READ_FAILED"));
    assert!(
        failures[0]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Can't read this file's tags"))
    );
    assert!(
        failures[0]["action"]
            .as_str()
            .is_some_and(|action| !action.is_empty())
    );
    let (status, _) = get("/api/v3/library/scan/runs/nope/failures".into()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The scan queued the album for identification; the hold keeps it.
    let (status, body) = get("/api/v3/library/activity".into()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for stream in ["scan", "identification", "operation", "catalog"] {
        assert!(body["revisions"][stream].is_u64(), "{stream} revision");
    }
    let card = identification_card(&body).expect("identification card");
    assert_eq!(card["waiting_count"], json!(1));
    rig.release_identification();
    let track = rig
        .scan_store
        .track_at("music", "album-a/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    rig.identified(&album, 1).await;
    rig.stop().await;
}

/// A folder added on the settings page is scanned as soon as it is saved,
/// and the scan covers that folder only.
#[tokio::test]
async fn a_folder_added_in_settings_is_scanned_at_once_and_alone() {
    let app = TestApp::start("lib-settings-folder").await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let first = app.config.root_app_dir.join("first");
    plant(&first, "a/01.flac", "management_full.flac");
    app.add_library_folder("first", &first).await;
    let second = app.config.root_app_dir.join("second");
    plant(&second, "b/01.flac", "management_full.flac");
    let runs = || async {
        let (status, current) = app
            .call("GET", "/api/v3/library/scan/runs/current", &headers, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{current}");
        let (status, history) = app
            .call(
                "GET",
                "/api/v3/library/scan/runs/history?limit=50",
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{history}");
        [&current["active"], &current["queued"]]
            .into_iter()
            .chain(history["items"].as_array().expect("runs"))
            .filter_map(|run| run["id"].as_str().map(str::to_owned))
            .collect::<Vec<String>>()
    };
    let before = runs().await;

    let (status, mut settings) = app
        .call("GET", "/api/v3/settings/library", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    let revision = settings["policy_revision"].clone();
    settings["library_roots"]
        .as_array_mut()
        .expect("roots")
        .push(json!({"id": "second", "path": second.to_string_lossy(), "label": "second"}));
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/library",
            &headers,
            Some(json!({"settings": settings, "expected_policy_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let root = body["library_roots"]
        .as_array()
        .expect("roots")
        .iter()
        .find(|root| root["path"] == json!(second.to_string_lossy()))
        .unwrap_or_else(|| panic!("the new folder is saved: {body}"))["id"]
        .as_str()
        .expect("root id")
        .to_owned();
    // The scan is asked for before the route answers.
    let new: Vec<String> = runs()
        .await
        .into_iter()
        .filter(|run| !before.contains(run))
        .collect();
    assert_eq!(new.len(), 1, "one scan for the new folder: {new:?}");
    app.scan_ended(&new[0]).await;
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/scan/runs/{}", new[0]),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let scopes = body["scopes"].as_array().expect("scopes");
    assert_eq!(scopes.len(), 1, "{body}");
    assert_eq!(scopes[0]["root_id"], json!(root), "{body}");
    let after: Vec<String> = runs()
        .await
        .into_iter()
        .filter(|run| !before.contains(run))
        .collect();
    assert_eq!(after, new, "no other scan followed");
    app.stop().await;
}

/// A file moved by hand keeps its ids on the next scan: a lone file keeps
/// its track, so the favorites and play history that name it follow the
/// file and no second row is made; of two copies of one album in different
/// folders (two albums, which the duplicate tools compare), the one moved
/// keeps its own track and album.
#[tokio::test]
async fn a_file_moved_by_hand_keeps_its_ids() {
    let case = "one file";
    let (_scratch, library, music) = bare_library("lib-move").await;
    let old = plant(&music, "before/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "before/01.flac")
        .unwrap()
        .expect("track indexed");
    library
        .scan_store
        .db()
        .run_sql(&format!(
            "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
             INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('listener', 'track', '{track}', 0); \
             INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
             artist_name, played_at) VALUES ('play-1', 'listener', '{track}', 'Song', \
             'Artist', 1767225600000);"
        ))
        .expect("favorite and play seed");

    let new = music.join("after/01.flac");
    std::fs::create_dir_all(new.parent().expect("parent")).expect("mkdir");
    std::fs::rename(&old, &new).expect("move by hand");
    rescan(&library).await;

    assert_eq!(
        library
            .scan_store
            .track_at("music", "after/01.flac")
            .unwrap(),
        Some(track.clone()),
        "{case}: the moved file continues its track"
    );
    let following = library
        .scan_store
        .db()
        .query_i64(&format!(
            "SELECT (SELECT COUNT(*) FROM catalog_user_favorites f JOIN local_tracks t \
             ON t.id = f.item_id WHERE t.id = '{track}' AND t.availability = 'indexed') \
             + (SELECT COUNT(*) FROM library_play_history h JOIN local_tracks t \
             ON t.id = h.local_track_id WHERE t.id = '{track}' \
             AND t.relative_path = 'after/01.flac' AND t.availability = 'indexed')"
        ))
        .expect("count reads");
    assert_eq!(following, 2, "{case}: favorite and history follow the file");
    assert_eq!(
        library
            .scan_store
            .db()
            .query_i64("SELECT COUNT(*) FROM local_tracks")
            .expect("count reads"),
        1,
        "{case}: no second row for the moved file"
    );

    let case = "one of two copies";
    let (_scratch, library, music) = bare_library("lib-copies").await;
    let copy_a = plant(&music, "flac/01.flac", "flac_full_01.flac");
    let copy_b = plant(&music, "lossy/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let track_a = library
        .scan_store
        .track_at("music", "flac/01.flac")
        .unwrap()
        .expect("copy a indexed");
    let track_b = library
        .scan_store
        .track_at("music", "lossy/01.flac")
        .unwrap()
        .expect("copy b indexed");
    let album_a = library
        .scan_store
        .album_for_track(&track_a)
        .unwrap()
        .expect("album a");
    let album_b = library
        .scan_store
        .album_for_track(&track_b)
        .unwrap()
        .expect("album b");
    assert_ne!(album_a, album_b, "{case}: copies are separate albums");

    let moved = music.join("archive/01.flac");
    std::fs::create_dir_all(moved.parent().expect("parent")).expect("mkdir");
    std::fs::rename(&copy_b, &moved).expect("move one copy");
    rescan(&library).await;

    assert_eq!(
        library
            .scan_store
            .track_at("music", "archive/01.flac")
            .unwrap(),
        Some(track_b.clone()),
        "{case}: the moved copy keeps its track"
    );
    assert_eq!(
        library.scan_store.album_for_track(&track_b).unwrap(),
        Some(album_b),
        "{case}"
    );
    assert_eq!(
        library.scan_store.album_for_track(&track_a).unwrap(),
        Some(album_a),
        "{case}"
    );
    assert!(copy_a.is_file(), "{case}");
}

/// An album whose files went away in an earlier scan is not handed to a
/// new album that happens to share its names: that one is another
/// release, and the old identity stays where it was.
#[tokio::test]
async fn long_missing_album_is_not_taken_over() {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let rig = Rig::start("lib-no-takeover").await;
    let music = rig.app.config.root_app_dir.join("music");
    let green = plant(&music, "green/01.flac", "flac_full_02.flac");
    // Something stays, so the walk is not an empty mount point.
    plant(&music, "keep/01.flac", "flac_no_tags.flac");
    rig.app.add_library_folder("music", &music).await;
    let old_track = rig
        .scan_store
        .track_at("music", "green/01.flac")
        .unwrap()
        .expect("track indexed");
    let old_album = rig
        .scan_store
        .album_for_track(&old_track)
        .unwrap()
        .expect("album");
    std::fs::remove_file(&green).expect("delete");
    rig.app.scan_library().await;
    assert_eq!(
        rig.scan_store.track_at("music", "green/01.flac").unwrap(),
        None
    );

    // Another release under the same names: other songs, no shared ids.
    let red = plant(&music, "red/01.flac", "flac_compilation_01.flac");
    save_tags(
        &red,
        &[
            TagEdit::new(TagField::Album, vec!["OK Computer".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, vec!["Radiohead".to_owned()]),
        ],
    )
    .expect("renamed");
    rig.app.scan_library().await;

    let new_track = rig
        .scan_store
        .track_at("music", "red/01.flac")
        .unwrap()
        .expect("new track indexed");
    assert_ne!(new_track, old_track);
    let new_album = rig
        .scan_store
        .album_for_track(&new_track)
        .unwrap()
        .expect("album");
    assert_ne!(new_album, old_album, "a long-gone album is not reused");
    rig.stop().await;
}

/// An automatic identity write never replaces a person's album or track
/// row, even when the caller's own check for one was skipped or failed.
#[tokio::test]
async fn automatic_write_keeps_a_manual_identity() {
    use droppedneedle_library::identify::models::{AlbumIdentity, DecisionSource, TrackIdentity};

    let (_scratch, library, music) = bare_library("lib-manual-identity").await;
    plant(&music, "album/01.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "album/01.flac")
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
        .run_sql(&format!(
            "DELETE FROM local_album_external_identities; \
             DELETE FROM local_track_external_identities; \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
             VALUES ('{album}', 'musicbrainz', 'rg-chosen', 'rel-chosen', 'manual', 0, 3); \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, decision_source, selected_at, row_revision) \
             VALUES ('{track}', 'musicbrainz', 'rec-chosen', 'legacy_import', 0, 3);"
        ))
        .expect("identity seed");

    let store = &library.identify_store;
    store
        .save_album_identity(AlbumIdentity {
            local_album_id: album.clone(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some("rg-download".to_owned()),
            release_mbid: Some("rel-download".to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
    store
        .save_track_identity(TrackIdentity {
            local_track_id: track.clone(),
            provider: "musicbrainz".to_owned(),
            recording_mbid: Some("rec-download".to_owned()),
            release_mbid: None,
            release_track_mbid: None,
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();

    let kept = store
        .album_identity(&album)
        .unwrap()
        .expect("album identity");
    assert_eq!(kept.decision_source, DecisionSource::Manual);
    assert_eq!(kept.release_group_mbid.as_deref(), Some("rg-chosen"));
    assert_eq!(kept.release_mbid.as_deref(), Some("rel-chosen"));
    assert_eq!(kept.row_revision, 3);
    let kept = store
        .track_identity(&track)
        .unwrap()
        .expect("track identity");
    assert_eq!(kept.decision_source, DecisionSource::LegacyImport);
    assert_eq!(kept.recording_mbid.as_deref(), Some("rec-chosen"));
    assert_eq!(kept.row_revision, 3);

    // A row no person decided stays revisable.
    library
        .scan_store
        .db()
        .run_sql("UPDATE local_track_external_identities SET decision_source = 'embedded';")
        .expect("source flipped");
    store
        .save_track_identity(TrackIdentity {
            local_track_id: track.clone(),
            provider: "musicbrainz".to_owned(),
            recording_mbid: Some("rec-download".to_owned()),
            release_mbid: None,
            release_track_mbid: None,
            decision_source: DecisionSource::Automatic,
            row_revision: 4,
        })
        .unwrap();
    let revised = store
        .track_identity(&track)
        .unwrap()
        .expect("track identity");
    assert_eq!(revised.recording_mbid.as_deref(), Some("rec-download"));
}

/// An approval that cannot seal its identity fails as a whole: the
/// caller gets the error and the review stays pending.
#[tokio::test]
async fn failed_approval_leaves_the_review_pending() {
    use droppedneedle_library::jobs::models::OperationError;

    let (scratch, library, music) = bare_library("lib-approve-fail").await;
    plant(&music, "album/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "album/01.flac")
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
    let review_id = file_edition_review(&library.identify_store, &album);
    assert_eq!(
        library
            .identify_store
            .get(&review_id)
            .unwrap()
            .expect("review")
            .state,
        droppedneedle_library::identify::models::ReviewState::Pending
    );
    library
        .scan_store
        .db()
        .run_sql(
            "CREATE TRIGGER refuse_identity BEFORE INSERT \
             ON local_album_external_identities BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .expect("trigger installs");

    let refused = crate::common::library::operations(&library).approve_review(
        &review_id,
        1,
        &format!("rg-1:{REL_1}"),
        "curator",
    );
    assert!(
        matches!(refused, Err(OperationError::Store(_))),
        "a store failure is an error, not an approval"
    );
    assert_eq!(
        library
            .identify_store
            .get(&review_id)
            .unwrap()
            .expect("review")
            .state,
        droppedneedle_library::identify::models::ReviewState::Pending,
        "review stays pending"
    );
}

/// A publish journal for a root that is gone never stops boot: recovery
/// finishes, leaves the bundle as it is for a later pass (its root may
/// come back), and reports it held.
#[tokio::test]
async fn journal_on_a_removed_root_waits() {
    let (scratch, first, music) = bare_library("lib-journal-gone").await;
    plant(&music, "album/01.flac", "flac_full_01.flac");
    add_music_root(&first, &music).await;
    first
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, source_root, \
             source_rel, dest_root, dest_rel, staged, staged_sha256, state) \
             VALUES ('j-1', 'bundle-1', 'audio', 'removed', 'a/01.flac', 'removed', \
             'b/01.flac', '/nowhere/.staged', 'abc', 'cleanup_pending');",
        )
        .expect("journal seed");
    drop(first);

    let library = open_library(&scratch).await;
    let recovery = crate::common::library::services(&library)
        .run_recovery()
        .await;

    assert_eq!(recovery.publish_recoveries.len(), 1);
    assert!(recovery.publish_recoveries[0].1.starts_with("Deferred"));
    assert_eq!(
        library.held_bundles.list().expect("held reads"),
        vec!["bundle-1".to_owned()]
    );
    assert_eq!(
        library
            .scan_store
            .db()
            .query_i64(
                "SELECT COUNT(*) FROM library_publish_journal \
                 WHERE id = 'j-1' AND state = 'cleanup_pending'"
            )
            .expect("state reads"),
        1,
        "the bundle is left as it was"
    );
    library
        .publishing
        .publish_tick()
        .expect("maintenance retries");
    assert_eq!(
        library.held_bundles.list().expect("held reads"),
        vec!["bundle-1".to_owned()]
    );
}

/// Identification state is durable: a job the scan queued survives a
/// restart, and a curator's approval stays a manual identity after the
/// next one.
#[tokio::test]
async fn identification_survives_restarts() {
    use droppedneedle_library::identify::models::DecisionSource;

    let rig = Rig::start("lib-identify-restart").await;
    rig.identify.recall_from(ambiguous_from);
    // Held, so the job the scan queues is still waiting at the restart.
    rig.hold_identification().await;
    let music = rig.app.config.root_app_dir.join("music");
    plant(&music, "album/01.flac", "flac_full_01.flac");
    rig.app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");

    // The scan-queued job is still there for the restart, read before the
    // restarted loop can claim it.
    let (app, waiting) = rig
        .app
        .while_stopped(|config| {
            droppedneedle_kernel::db::open_connection(&config.library_db_path)
                .expect("database opens")
                .query_row(
                    "SELECT COUNT(*) FROM library_identify_jobs \
                     WHERE state = 'queued' AND attempts = 0",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .expect("queue reads")
        })
        .await;
    let rig = Rig { app, ..rig };
    assert_eq!(waiting, 1, "queued job survives");
    rig.identified(&album, 1).await;
    rig.choose_first_edition(&album).await;

    let rig = rig.restart().await;
    let identity = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("identity survives");
    assert_eq!(identity.decision_source, DecisionSource::Manual);
    assert_eq!(identity.release_mbid.as_deref(), Some(REL_1));
    rig.stop().await;
}

/// Identify the album, then have a person choose the first of two tied
/// editions (the automatic pass only keeps a best guess).
async fn approve_first_candidate(library: &LibrarySetup, identify: &FakeProviders, album: &str) {
    identify.set_recall(ambiguous_recall(&library.identify_store, album));
    assert_eq!(library.identification.identify_tick().await, 1);
    choose_first_edition(library, album).await;
}

/// What a person saw, then a scan changed it: a file rewritten moves its
/// track's revision, and a file added or a new album title moves its
/// album's listing revision, so a removal sent from the old view moves
/// nothing. A scan that finds nothing new moves nothing either, or every
/// removal after a scan would be refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_after_a_scan_changed_what_was_seen_moves_nothing() {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let rig = Rig::start("lib-remove-scanned").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let first = plant(&music, "One/LP/01.flac", "flac_full_01.flac");
    let second = plant(&music, "One/LP/02.flac", "flac_full_02.flac");
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "One/LP/02.flac")
        .unwrap()
        .expect("track indexed");
    let track_uri = format!("/api/v3/library/tracks/{track}");
    let album: String = app
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("album id");
    let album_uri = format!("/api/v3/library/albums/{album}");
    let shown_track = || async {
        let (status, body) = app
            .call("GET", &format!("{album_uri}/status"), &headers, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["tracks"]
            .as_array()
            .expect("tracks")
            .iter()
            .find(|held| held["id"] == json!(track))
            .and_then(|held| held["row_revision"].as_i64())
            .expect("row revision")
    };
    let album_query = || async {
        let (status, body) = app.call("GET", &album_uri, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        format!(
            "expected_revision={}&expected_listing_revision={}&delete_files=true",
            body["row_revision"], body["listing_revision"]
        )
    };

    let seen = shown_track().await;
    let seen_album = album_query().await;
    app.scan_library().await;
    assert_eq!(shown_track().await, seen, "nothing changed on disk");
    assert_eq!(album_query().await, seen_album, "nothing changed on disk");

    save_tags(
        &second,
        &[TagEdit::verbatim(
            TagField::Title,
            vec!["Retitled".to_owned()],
        )],
    )
    .expect("file rewritten");
    app.scan_library().await;
    let (status, body) = app
        .call(
            "DELETE",
            &format!("{track_uri}?expected_revision={seen}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    assert!(second.exists(), "the rewritten file stays");

    let seen = album_query().await;
    let third = plant(&music, "One/LP/03.flac", "flac_full_02.flac");
    save_tags(
        &third,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Track 3".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["3".to_owned()]),
        ],
    )
    .expect("third track tagged");
    app.scan_library().await;
    let (status, body) = app
        .call("DELETE", &format!("{album_uri}?{seen}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    assert!(
        first.exists() && second.exists() && third.exists(),
        "no file moved"
    );

    // A new album title keeps the album and its row revision, which other
    // readers compare, and moves its listing revision.
    let seen = album_query().await;
    let (_, shown) = app.call("GET", &album_uri, &headers, None).await;
    let renamed = shown["title"].as_str().expect("title").to_uppercase();
    assert_ne!(
        json!(renamed),
        shown["title"],
        "the fixture's title has lower case"
    );
    for file in [&first, &second, &third] {
        save_tags(
            file,
            &[TagEdit::verbatim(TagField::Album, vec![renamed.clone()])],
        )
        .expect("album retitled");
    }
    app.scan_library().await;
    let (status, now) = app.call("GET", &album_uri, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{now}");
    assert_eq!(now["title"], json!(renamed), "the same album, renamed");
    assert_eq!(now["row_revision"], shown["row_revision"]);
    assert_ne!(now["listing_revision"], shown["listing_revision"]);
    let (status, body) = app
        .call("DELETE", &format!("{album_uri}?{seen}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    assert!(
        first.exists() && second.exists() && third.exists(),
        "no file moved after the rename"
    );

    let current = album_query().await;
    let (status, body) = app
        .call("DELETE", &format!("{album_uri}?{current}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !first.exists() && !second.exists() && !third.exists(),
        "what the page now shows is removed"
    );
    rig.stop().await;
}

/// An album removal names the row a person saw: a moved revision, or an old
/// id that now leads to another album, is refused and nothing moves.
#[tokio::test(flavor = "multi_thread")]
async fn an_album_removal_names_the_row_it_saw() {
    let rig = Rig::start("lib-remove-stale").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let one = plant(&music, "One/LP/01.flac", "flac_full_01.flac");
    let two = plant(&music, "Two/LP/01.flac", "flac_full_01.flac");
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
    let (album, other) = (album_at("One/LP/01.flac"), album_at("Two/LP/01.flac"));
    assert_ne!(album, other);
    let seen = |id: String| {
        let headers = &headers;
        async move {
            let uri = format!("/api/v3/library/albums/{id}");
            let (status, body) = app.call("GET", &uri, headers, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            format!(
                "expected_revision={}&expected_listing_revision={}&delete_files=true",
                body["row_revision"], body["listing_revision"]
            )
        }
    };
    let refused = |id: String, query: String| {
        let headers = &headers;
        let files = [&one, &two];
        async move {
            let uri = format!("/api/v3/library/albums/{id}?{query}");
            let (status, body) = app.call("DELETE", &uri, headers, None).await;
            assert_eq!(status, StatusCode::CONFLICT, "{uri}: {body}");
            assert_eq!(body["error"]["code"], json!("STALE_REVISION"), "{uri}");
            assert!(
                files.iter().all(|file| file.exists()),
                "{uri}: a file moved"
            );
        }
    };

    let shown = seen(album.clone()).await;
    rig.scan_store
        .db()
        .run_sql(&format!(
            "UPDATE local_albums SET row_revision = row_revision + 1 WHERE id = '{album}'"
        ))
        .expect("row bumped");
    refused(album.clone(), shown).await;

    // The revision its old id sends is not the revision of the album the id
    // now leads to, even when the numbers agree.
    rig.scan_store
        .db()
        .run_sql(&format!(
            "UPDATE local_albums SET retired_into_album_id = '{other}' WHERE id = '{album}'"
        ))
        .expect("album merged");
    let current = seen(other.clone()).await;
    refused(album.clone(), current).await;
    rig.stop().await;
}

/// Values a new edit could never carry (a `3/12` track number, a
/// free-text date) come back exactly when a retag is undone.
#[tokio::test]
async fn undo_restores_values_no_new_edit_could_write() {
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library("lib-undo-raw").await;
    let file = plant(&music, "album/01.flac", "management_full.flac");
    save_tags(
        &file,
        &[
            TagEdit::verbatim(TagField::TrackNumber, vec!["3/12".to_owned()]),
            TagEdit::verbatim(TagField::Date, vec!["circa 1970".to_owned()]),
        ],
    )
    .expect("odd values planted");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    approve_first_candidate(&library, &scratch.identify, &album).await;
    let before = read_fields(track_file(&file)).expect("fields read");

    let bundle = publish_one(
        &library,
        PlanKind::SamePath,
        &album,
        "album/01.flac",
        None,
        &[("date", "2001")],
    );
    let retagged = read_fields(track_file(&file)).expect("fields read");
    assert_eq!(retagged[&TagField::Date], vec!["2001".to_owned()]);
    assert_ne!(retagged[&TagField::TrackNumber], vec!["3/12".to_owned()]);

    crate::common::library::services(&library)
        .management
        .undo_bundle(&bundle, None)
        .expect("undo publishes");
    assert_eq!(read_fields(track_file(&file)).expect("fields read"), before);
}

/// A backup carries the undo copies with the database: restored into an
/// empty folder, it still undoes a change made before the backup and
/// still restores originals. A copy the backup lost does not stop the
/// restore; it is listed, and only the file that needed it is left out.
#[tokio::test]
async fn a_restored_backup_still_undoes_and_restores_originals() {
    use droppedneedle_kernel::db::undo_dir::{UNDO_DIR_NAME, UndoDir};
    use droppedneedle_kernel::db::{BackupService, CancelFlag};
    use droppedneedle_library::management::after_apply::UndoBundleError;
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::service::ServiceError;
    use droppedneedle_library::tags::read_fields;

    let (scratch, library, music) = bare_library("lib-backup-round-trip").await;
    let first = plant(&music, "album/01.flac", "flac_full_01.flac");
    let second = plant(&music, "album/02.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let track = |rel: &str| {
        library
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed")
    };
    let (one, two) = (track("album/01.flac"), track("album/02.flac"));
    let album = library
        .scan_store
        .album_for_track(&one)
        .unwrap()
        .expect("album");
    approve_first_candidate(&library, &scratch.identify, &album).await;
    let original = read_fields(track_file(&first)).expect("fields read");
    let retag = |rel: &str, title: &str| {
        publish_one(
            &library,
            PlanKind::SamePath,
            &album,
            rel,
            None,
            &[("title", title)],
        )
    };
    retag("album/01.flac", "First pass");
    let first_pass = read_fields(track_file(&first)).expect("fields read");
    let later = retag("album/01.flac", "Second pass");
    let other = retag("album/02.flac", "Other");
    let other_title = read_fields(track_file(&second)).expect("fields read");

    let backups = scratch.join("backups");
    let service = BackupService::new(
        &scratch.join("app.db"),
        &backups,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        false,
    );
    let report = service
        .backup(
            droppedneedle_kernel::db::BackupKind::Manual,
            None,
            &CancelFlag::never(),
        )
        .await
        .expect("backup runs");
    // The pool loses the copy the second file's undo and original need.
    let lost: String = scratch_db(&scratch)
        .query_row(
            "SELECT blob_sha256 FROM library_publish_baselines WHERE track_id = ?1",
            [&two],
            |row| row.get(0),
        )
        .expect("baseline kept");
    let pool = UndoDir::new(backups.join(UNDO_DIR_NAME));
    assert!(pool.remove(&pool.hold_exclusive().unwrap(), &lost).unwrap());

    let restored = Scratch {
        dir: ScratchDir::new("lib-backup-round-trip-restored"),
        identify: scratch.identify.clone(),
        enrichment: None,
    };
    let target = restored.join("data");
    let outcome = service
        .restore(&report.path, &target, "library.db", false)
        .expect("restore runs");
    assert_eq!(outcome.undo_missing, vec![lost]);
    // Move the restored database and its undo folder to where the
    // library opens them, with the settings beside them.
    std::fs::rename(target.join("library.db"), restored.join("app.db")).unwrap();
    std::fs::rename(target.join(UNDO_DIR_NAME), restored.join(UNDO_DIR_NAME)).unwrap();
    rusqlite::Connection::open(scratch.join("settings.db"))
        .unwrap()
        .backup(
            rusqlite::MAIN_DB,
            restored.join("settings.db"),
            rusqlite::backup::NO_PROGRESS,
        )
        .unwrap();
    let library = open_library(&restored).await;

    crate::common::library::services(&library)
        .management
        .undo_bundle(&later, None)
        .expect("undo of a change made before the backup publishes");
    assert_eq!(
        read_fields(track_file(&first)).expect("fields read"),
        first_pass
    );
    match crate::common::library::services(&library)
        .management
        .undo_bundle(&other, None)
    {
        Err(UndoBundleError::Service(ServiceError::Conflict { message })) => {
            assert!(message.contains("copy_missing"), "{message}")
        }
        Err(error) => panic!("an undo with no saved copy failed otherwise: {error:?}"),
        Ok(_) => panic!("an undo with no saved copy went ahead"),
    }
    library
        .publishing
        .baseline_restore(&[one, two])
        .expect("restore of originals publishes");
    assert_eq!(
        read_fields(track_file(&first)).expect("fields read"),
        original
    );
    assert_eq!(
        read_fields(track_file(&second)).expect("fields read"),
        other_title
    );
}

/// Baseline restore takes a file back to how it was before its first
/// managed write, removing fields a later write added: organize first
/// (no tags written), retag second, restore last.
#[tokio::test]
async fn baseline_restore_removes_fields_added_later() {
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::tags::{TagField, read_fields};

    let (scratch, library, music) = bare_library("lib-baseline-added").await;
    let file = plant(&music, "album/01.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    approve_first_candidate(&library, &scratch.identify, &album).await;
    let before = read_fields(track_file(&file)).expect("fields read");
    assert!(!before.contains_key(&TagField::MusicBrainzReleaseId));

    publish_one(
        &library,
        PlanKind::Move,
        &album,
        "album/01.flac",
        Some("moved/01.flac"),
        &[],
    );
    publish_one(
        &library,
        PlanKind::SamePath,
        &album,
        "moved/01.flac",
        None,
        &[],
    );
    let moved = music.join("moved/01.flac");
    let retagged = read_fields(track_file(&moved)).expect("fields read");
    assert_eq!(
        retagged[&TagField::MusicBrainzReleaseId],
        vec![REL_1.to_owned()]
    );

    library
        .publishing
        .baseline_restore(std::slice::from_ref(&track))
        .expect("restore publishes");
    assert!(file.is_file(), "the file is back where it started");
    assert_eq!(read_fields(track_file(&file)).expect("fields read"), before);
}

/// The loudness loop measures each track once, from its file, and the
/// levelling read answers the measured numbers first and the file's tags
/// second. A move by the publisher keeps the measurement and leaves nothing
/// to measure; a file whose bytes change, once a scan has read it again, is
/// answered from its tags until the next pass measures that file alone. A
/// file cut off before its end, and not changing, is kept as unmeasurable
/// and not read again.
#[tokio::test]
async fn each_track_is_measured_once_until_its_file_changes() {
    use droppedneedle_library::loudness::{Pace, Sweep, TrackLevels};
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library("lib-loudness").await;
    plant(&music, "One/LP/01.flac", "flac_full_01.flac");
    plant(&music, "One/LP/02.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "One/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let loudness = library.loudness.clone();
    let mut sweep = Sweep::default();
    let unpaced = Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    let mut pass = || {
        loudness
            .pass(&mut sweep, &unpaced, &|| false, &|_| true)
            .expect("pass runs")
    };
    let levels = |id: &str| library.loudness.levels(id).expect("levels read");
    use droppedneedle_library::loudness::LoudnessSource;
    use droppedneedle_library::tags::forensics::{FlacMd5Status, TranscodeVerdict};
    // The fixtures are digital silence: measured, they have a peak of 0,
    // verified FLAC MD5, inconclusive spectral cutoff, and flat waveform.
    let measured = TrackLevels {
        track_gain_db: None,
        track_peak: Some(0.0),
        album_gain_db: None,
        album_peak: Some(0.0),
        edges: None,
        flac_md5_status: Some(FlacMd5Status::Pass),
        transcode_verdict: Some(TranscodeVerdict::Inconclusive),
        waveform_peaks: Some(vec![0u8; 80]),
        waveform_rms: Some(vec![0u8; 80]),
        loudness_source: Some(LoudnessSource::Measured),
        ..TrackLevels::default()
    };

    assert_eq!(
        levels(&track),
        Some(TrackLevels::default()),
        "nothing measured yet"
    );
    assert_eq!(levels("no-such-track"), None);
    let first = pass();
    assert_eq!((first.decoded, first.kept, first.finished), (2, 2, true));
    assert_eq!(levels(&track), Some(measured.clone()));
    assert_eq!(pass().decoded, 0, "each track is measured once");

    approve_first_candidate(&library, &scratch.identify, &album).await;
    publish_one(
        &library,
        PlanKind::Move,
        &album,
        "One/LP/01.flac",
        Some("Moved/01.flac"),
        &[],
    );
    assert_eq!(
        library
            .scan_store
            .track_at("music", "Moved/01.flac")
            .unwrap(),
        Some(track.clone())
    );
    assert_eq!(
        levels(&track),
        Some(measured.clone()),
        "a move keeps the measurement"
    );
    assert_eq!(pass().decoded, 0, "a move leaves nothing to measure");

    save_tags(
        &music.join("Moved/01.flac"),
        &[
            TagEdit::verbatim(TagField::ReplayGainTrackGain, vec!["-3.00 dB".to_owned()]),
            TagEdit::verbatim(TagField::ReplayGainTrackPeak, vec!["0.500000".to_owned()]),
        ],
    )
    .expect("file rewritten");
    rescan(&library).await;
    assert_eq!(
        levels(&track),
        Some(TrackLevels {
            track_gain_db: Some(-3.0),
            track_peak: Some(0.5),
            loudness_source: Some(LoudnessSource::Tags),
            ..TrackLevels::default()
        }),
        "a changed file is answered from its tags until it is measured again"
    );
    let again = pass();
    assert_eq!((again.decoded, again.kept), (1, 1), "only the changed file");
    assert_eq!(
        levels(&track),
        Some(measured),
        "measured first, tags second"
    );

    let whole = std::fs::read(fixtures_dir().join("management_full.flac")).expect("fixture");
    // Cut before the last two frames: the reader lets one missing frame go.
    let cut_at = (0..whole.len() - 1)
        .rev()
        .filter(|&at| whole[at] == 0xFF && whole[at + 1] == 0xF8)
        .nth(1)
        .expect("the fixture has two frames or more");
    std::fs::create_dir_all(music.join("Cut")).expect("mkdir");
    std::fs::write(music.join("Cut/01.flac"), &whole[..cut_at]).expect("cut copy");
    rescan(&library).await;
    let cut = library
        .scan_store
        .track_at("music", "Cut/01.flac")
        .unwrap()
        .expect("cut track indexed");
    assert_eq!(
        (pass().decoded, pass().decoded),
        (1, 0),
        "a cut file is read once"
    );
    assert_eq!(
        library
            .scan_store
            .db()
            .query_i64(&format!(
                "SELECT COUNT(*) FROM library_loudness_measurements \
                 WHERE local_track_id = '{cut}' AND outcome = 'unmeasurable'"
            ))
            .expect("count reads"),
        1,
        "a file cut short for good is kept as unmeasurable"
    );
}

/// A 20-second mono WAV at 8 kHz: a second of silence, a 440 Hz tone at
/// -12 dBFS for 14 seconds, a 4-second fade down 60 dB, then a second of
/// silence.
fn fading_tone_wav() -> Vec<u8> {
    let rate = 8_000u32;
    let samples: Vec<i16> = (0..rate * 20)
        .map(|at| {
            let seconds = f64::from(at) / f64::from(rate);
            let dbfs = match seconds {
                s if !(1.0..19.0).contains(&s) => return 0,
                s if s < 15.0 => -12.0,
                s => -12.0 - 15.0 * (s - 15.0),
            };
            let tone = (2.0 * std::f64::consts::PI * 440.0 * seconds).sin();
            (tone * 10f64.powf(dbfs / 20.0) * f64::from(i16::MAX)) as i16
        })
        .collect();
    let data_len = u32::try_from(samples.len() * 2).expect("small");
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel, the rate, bytes a second, bytes a frame, bits.
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

/// The loudness pass also finds where a song's sound starts, fades out and
/// ends, and the levelling read serves them. A row measured before the
/// current version keeps serving its levelling numbers but no edges, and
/// is measured again; an unmeasurable one is not tried again for it.
#[tokio::test]
async fn sound_edges_are_served_and_old_measurements_are_measured_again() {
    use droppedneedle_library::loudness::{Pace, Sweep, TrackLevels};

    let (_scratch, library, music) = bare_library("lib-loudness-edges").await;
    std::fs::create_dir_all(music.join("Tone")).expect("mkdir");
    std::fs::write(music.join("Tone/01.wav"), fading_tone_wav()).expect("tone written");
    let whole = std::fs::read(fixtures_dir().join("management_full.flac")).expect("fixture");
    let cut_at = (0..whole.len() - 1)
        .rev()
        .filter(|&at| whole[at] == 0xFF && whole[at + 1] == 0xF8)
        .nth(1)
        .expect("the fixture has two frames or more");
    std::fs::create_dir_all(music.join("Cut")).expect("mkdir");
    std::fs::write(music.join("Cut/01.flac"), &whole[..cut_at]).expect("cut copy");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "Tone/01.wav")
        .unwrap()
        .expect("tone indexed");
    let loudness = library.loudness.clone();
    let mut sweep = Sweep::default();
    let unpaced = Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    let mut pass = || {
        loudness
            .pass(&mut sweep, &unpaced, &|| false, &|_| true)
            .expect("pass runs")
    };
    let levels = || {
        library
            .loudness
            .levels(&track)
            .expect("levels read")
            .expect("indexed")
    };

    assert_eq!(levels().edges, None, "nothing measured yet");
    assert_eq!(pass().decoded, 2);
    let measured = levels();
    let edges = measured.edges.expect("the tone's edges are served");
    assert!(edges.sound_start_ms <= 1_000, "{edges:?}");
    assert!((15_000..16_500).contains(&edges.fade_start_ms), "{edges:?}");
    assert!((17_500..19_000).contains(&edges.sound_end_ms), "{edges:?}");

    let db = library.scan_store.db();
    db.run_sql(
        "UPDATE library_loudness_measurements SET measure_version = 1, \
         sound_start_ms = NULL, fade_start_ms = NULL, sound_end_ms = NULL",
    )
    .expect("rows read as version 1");
    assert_eq!(
        levels(),
        TrackLevels {
            track_gain_db: measured.track_gain_db,
            track_peak: measured.track_peak,
            album_gain_db: measured.album_gain_db,
            album_peak: measured.album_peak,
            loudness_source: measured.loudness_source,
            ..TrackLevels::default()
        },
        "an old v1 measurement keeps its levelling numbers and serves no edges or v3 forensics"
    );
    let again = pass();
    assert_eq!(
        (again.decoded, again.kept),
        (1, 1),
        "only the measured file"
    );
    assert_eq!(levels(), measured, "measured again at this version");
    assert_eq!(
        db.query_i64(
            "SELECT COUNT(*) FROM library_loudness_measurements \
             WHERE measure_version = 1 AND outcome = 'unmeasurable'"
        )
        .expect("count reads"),
        1,
        "the unmeasurable file keeps its old row"
    );
}

/// A measured row that fails to measure again for a new version, with its
/// file unchanged, is rewritten honestly as unmeasurable at the new version:
/// stale levels are cleared and the row is not picked again on every pass.
#[tokio::test]
async fn a_failed_measure_again_records_unmeasurable_at_the_current_version() {
    use droppedneedle_library::loudness::{Pace, Sweep, TrackLevels};

    let (_scratch, library, music) = bare_library("lib-loudness-keep").await;
    std::fs::create_dir_all(music.join("Tone")).expect("mkdir");
    let path = music.join("Tone/01.wav");
    std::fs::write(&path, fading_tone_wav()).expect("tone written");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "Tone/01.wav")
        .unwrap()
        .expect("tone indexed");
    let loudness = library.loudness.clone();
    let mut sweep = Sweep::default();
    let unpaced = Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    let mut pass = || {
        loudness
            .pass(&mut sweep, &unpaced, &|| false, &|_| true)
            .expect("pass runs")
    };
    let levels = || {
        library
            .loudness
            .levels(&track)
            .expect("levels read")
            .expect("indexed")
    };
    assert_eq!(pass().decoded, 1);
    let measured = levels();
    assert!(measured.edges.is_some(), "{measured:?}");

    let db = library.scan_store.db();
    db.run_sql("UPDATE library_loudness_measurements SET measure_version = 1")
        .expect("row reads as version 1");
    let modified = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .expect("mtime");
    let size = fading_tone_wav().len();
    std::fs::write(&path, vec![0x5Au8; size]).expect("same size, no audio");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(modified))
        .expect("mtime put back");

    assert_eq!(pass().decoded, 1, "measured again for the version");
    assert_eq!(
        levels(),
        TrackLevels::default(),
        "a failed v3 re-measure clears the stale levels"
    );
    let (outcome, version, peak, blocks): (String, i64, Option<f64>, Option<Vec<u8>>) = db
        .read_blocking("test.measurement_row", |conn| {
            conn.query_row(
                "SELECT outcome, measure_version, peak, blocks \
                 FROM library_loudness_measurements WHERE local_track_id = ?1",
                rusqlite::params![&track],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .expect("measurement row reads");
    assert_eq!(outcome, "unmeasurable");
    assert_eq!(version, droppedneedle_library::loudness::MEASURE_VERSION);
    assert_eq!(peak, None, "a failed re-measure clears the old peak");
    assert_eq!(blocks, None, "a failed re-measure clears the old blocks");
    assert_eq!(pass().decoded, 0, "not picked again");
}

/// Save sound analysis's switch and pause.
fn sound_switch(library: &LibrarySetup, enabled: bool, paused: bool) {
    use droppedneedle_kernel::db::DurableLane;
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    library
        .settings
        .store()
        .update_blocking::<SoundAnalysisSettings, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.sound_analysis_enabled = enabled;
                stored.sound_analysis_paused = paused;
                Ok(stored)
            },
        )
        .expect("sound analysis saved");
}

/// Measure every file's loudness, which sound analysis waits for.
fn measure_loudness(library: &LibrarySetup) {
    let unpaced = droppedneedle_library::loudness::Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    let report = library
        .loudness
        .pass(
            &mut droppedneedle_library::loudness::Sweep::default(),
            &unpaced,
            &|| false,
            &|_| true,
        )
        .expect("loudness pass runs");
    assert!(report.finished, "{report:?}");
}

/// A sound engine that panics on one named file and delegates the rest.
struct PanickingEngine {
    panic_on: &'static str,
    inner: droppedneedle_sound::MusicnnEngine,
}

impl droppedneedle_library::sound::SoundEngine for PanickingEngine {
    fn ensure_loaded(&mut self) -> Result<(), String> {
        self.inner.ensure_loaded()
    }

    fn unload(&mut self) {
        self.inner.unload();
    }

    fn analyse_file(
        &self,
        file: droppedneedle_library::tags::TrackFile<'_>,
        deadline: std::time::Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<droppedneedle_library::sound::TrackSound, droppedneedle_library::sound::Unanalysed>
    {
        if file.path().ends_with(self.panic_on) {
            panic!("a decoder bug")
        }
        self.inner.analyse_file(file, deadline, stop)
    }
}

/// Sound analysis is off until an admin turns it on, and then reads each
/// track once, after the loudness loop has measured it: a moved file is not
/// read again, a changed one is, and a file under one patch keeps a row
/// saying so. It waits while anyone plays through a transcode, stops for a
/// scan and stops at the next file when switched off, keeping its rows;
/// paused it reads nothing and still answers. It never changes a file's
/// bytes.
#[tokio::test]
async fn each_track_is_analysed_once_when_sound_analysis_is_on() {
    use droppedneedle_library::scan::{ScanKind, ScanRequest, ScanTrigger};
    use droppedneedle_library::sound::{Pace, SoundOutcome, SoundWaitReason, Sweep};
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (_scratch, library, music) = bare_library("lib-sound").await;
    // Tagged, so a file moved by hand continues its track.
    for (number, fixture) in [("1", "sound_44k_stereo.flac"), ("2", "sound_96k_mono.flac")] {
        let file = plant(&music, &format!("Tone/LP/0{number}.flac"), fixture);
        let tag = |field, value: &str| TagEdit::verbatim(field, vec![value.to_owned()]);
        save_tags(
            &file,
            &[
                tag(TagField::AlbumArtist, "Tone"),
                tag(TagField::Artist, "Tone"),
                tag(TagField::Album, "LP"),
                tag(TagField::Title, &format!("Song {number}")),
                tag(TagField::TrackNumber, number),
            ],
        )
        .expect("fixture tagged");
    }
    plant(&music, "Short/LP/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let first_track = library
        .scan_store
        .track_at("music", "Tone/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    let db = library.scan_store.db();
    let rows = |outcome: &str| {
        db.query_i64(&format!(
            "SELECT COUNT(*) FROM library_sound_analyses WHERE outcome = '{outcome}'"
        ))
        .expect("count reads")
    };
    let sound = library.sound.clone();
    let mut sweep = Sweep::default();
    let unpaced = Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    let mut engine = droppedneedle_sound::MusicnnEngine::new();
    let mut pass = |busy: &dyn Fn() -> bool, rest: &dyn Fn(std::time::Duration) -> bool| {
        sound
            .pass(&mut sweep, &mut engine, &unpaced, &|| false, busy, rest)
            .expect("pass runs")
    };
    let idle = || false;
    let go_on = |_: std::time::Duration| true;
    let untouched = snapshot_tree(&music);

    let off = pass(&idle, &go_on);
    assert_eq!((off.read, off.kept), (0, 0), "off: nothing is read");
    assert_eq!(
        library.sound.vectors().expect("reads"),
        None,
        "off: nothing answers"
    );

    sound_switch(&library, true, false);
    let waited = pass(&idle, &go_on);
    assert_eq!(
        (waited.read, waited.held_back),
        (0, Some(SoundWaitReason::Loudness)),
        "loudness first"
    );
    measure_loudness(&library);
    let streaming = pass(&|| true, &go_on);
    assert_eq!(
        (streaming.read, streaming.held_back),
        (0, Some(SoundWaitReason::Streaming)),
        "it waits while someone plays through a transcode"
    );
    let first = pass(&idle, &go_on);
    assert_eq!((first.read, first.kept, first.finished), (3, 3, true));
    assert_eq!(
        (rows("analysed"), rows(SoundOutcome::TooShort.as_str())),
        (2, 1),
        "the short file keeps a row saying why"
    );
    let vectors = library.sound.vectors().expect("reads").expect("on");
    assert_eq!(vectors.tracks.len(), 2);
    assert!(
        vectors
            .tracks
            .iter()
            .all(|track| track.vector.len() == 200 && track.tags.len() == 50)
    );
    let stored = library
        .sound
        .track(&first_track)
        .expect("reads")
        .expect("analysed");
    assert_eq!(pass(&idle, &go_on).read, 0, "each track is read once");
    assert_eq!(snapshot_tree(&music), untouched, "no file's bytes change");
    let status = library.sound.status().expect("status reads");
    assert_eq!(
        (status.state, status.coverage.to_go()),
        (droppedneedle_library::sound::SoundState::Done, 0)
    );
    assert_eq!(
        (
            status.coverage.tracks,
            status.coverage.analysed,
            status.coverage.not_analysed
        ),
        (3, 2, 1)
    );
    assert_eq!(
        status
            .last_not_analysed
            .map(|last| (last.relative_path, last.outcome)),
        Some(("Short/LP/01.flac".to_owned(), SoundOutcome::TooShort))
    );

    // A long enough file cut off halfway, read at the production pace: it
    // keeps an undecodable row, is not read again, and the rest after it is
    // at least as long as it took.
    let whole = std::fs::read(fixtures_dir().join("sound_44k_stereo.flac")).expect("fixture");
    let damaged = &whole[..whole.len() / 2];
    std::fs::create_dir_all(music.join("Damaged")).expect("mkdir");
    std::fs::write(music.join("Damaged/01.flac"), damaged).expect("damaged copy");
    rescan(&library).await;
    measure_loudness(&library);
    let rested = std::cell::Cell::new(std::time::Duration::ZERO);
    let paced = library
        .sound
        .pass(
            &mut Sweep::default(),
            &mut droppedneedle_sound::MusicnnEngine::new(),
            &droppedneedle_library::sound::PACE,
            &|| false,
            &idle,
            &|wait| {
                rested.set(rested.get().max(wait));
                true
            },
        )
        .expect("pass runs");
    assert_eq!((paced.read, paced.kept), (1, 1));
    assert_eq!(rows(SoundOutcome::Undecodable.as_str()), 1);
    assert!(
        rested.get() >= paced.spent && rested.get() >= droppedneedle_library::sound::PACE.min_rest,
        "rested {:?} after {:?}",
        rested.get(),
        paced.spent
    );
    assert_eq!(
        pass(&idle, &go_on).read,
        0,
        "an undecodable file is not read again"
    );

    // A panic on one file costs that file, not the pass or the healthy
    // tracks sharing its batch.
    plant(&music, "Panics/01.flac", "sound_44k_stereo.flac");
    plant(&music, "Panics/02.flac", "sound_96k_mono.flac");
    rescan(&library).await;
    let panicking_track = library
        .scan_store
        .track_at("music", "Panics/01.flac")
        .unwrap()
        .expect("panicking track indexed");
    let healthy_track = library
        .scan_store
        .track_at("music", "Panics/02.flac")
        .unwrap()
        .expect("healthy track indexed");
    measure_loudness(&library);
    let survived = library
        .sound
        .pass(
            &mut Sweep::default(),
            &mut PanickingEngine {
                panic_on: "Panics/01.flac",
                inner: droppedneedle_sound::MusicnnEngine::new(),
            },
            &unpaced,
            &|| false,
            &idle,
            &go_on,
        )
        .expect("pass runs");
    assert_eq!(
        (survived.read, survived.kept, survived.finished),
        (2, 2, true)
    );
    assert_eq!(rows(SoundOutcome::Undecodable.as_str()), 2);
    assert_eq!(rows("analysed"), 3);
    assert_eq!(library.sound.track(&panicking_track).expect("reads"), None);
    assert!(
        library
            .sound
            .track(&healthy_track)
            .expect("reads")
            .is_some(),
        "healthy sibling in the same batch is still analysed"
    );

    std::fs::create_dir_all(music.join("Moved")).expect("mkdir");
    std::fs::rename(music.join("Tone/LP/01.flac"), music.join("Moved/01.flac")).expect("moved");
    rescan(&library).await;
    assert_eq!(
        library
            .scan_store
            .track_at("music", "Moved/01.flac")
            .unwrap(),
        Some(first_track.clone())
    );
    measure_loudness(&library);
    assert_eq!(pass(&idle, &go_on).read, 0, "a move leaves nothing to read");
    assert_eq!(
        library.sound.track(&first_track).expect("reads"),
        Some(stored.clone())
    );

    save_tags(
        &music.join("Moved/01.flac"),
        &[TagEdit::verbatim(
            TagField::Title,
            vec!["Changed".to_owned()],
        )],
    )
    .expect("file rewritten");
    rescan(&library).await;
    measure_loudness(&library);
    assert_eq!(
        library.sound.track(&first_track).expect("reads"),
        None,
        "a changed file is not answered from its old row"
    );
    let again = pass(&idle, &go_on);
    assert_eq!((again.read, again.kept), (1, 1), "only the changed file");
    assert_eq!(
        library.sound.track(&first_track).expect("reads"),
        Some(stored)
    );

    plant(&music, "More/LP/01.flac", "sound_44k_stereo.flac");
    plant(&music, "More/LP/02.flac", "sound_96k_mono.flac");
    plant(&music, "More/LP/03.flac", "sound_44k_stereo.flac");
    rescan(&library).await;
    measure_loudness(&library);
    let registry = library.core.live_registry();
    let scan_asked = |_: std::time::Duration| {
        library
            .coordinator
            .request_run(&ScanRequest {
                kind: ScanKind::Incremental,
                trigger: ScanTrigger::Manual,
                scopes: registry.scheduled_root_scopes(),
                requested_by_user_id: None,
                policy_revision: registry.fingerprint().to_owned(),
            })
            .expect("scan requested");
        true
    };
    let stopped = pass(&idle, &scan_asked);
    assert_eq!(
        (stopped.read, stopped.kept, stopped.held_back),
        (1, 1, Some(SoundWaitReason::Scan)),
        "a scan stops the pass at the next file and keeps what it read"
    );
    drain_scans(&library).await;

    let switched_off = |_: std::time::Duration| {
        sound_switch(&library, false, false);
        true
    };
    let off = pass(&idle, &switched_off);
    assert_eq!(
        (off.read, off.kept),
        (1, 1),
        "switched off, it stops at the next file"
    );
    assert_eq!(rows("analysed"), 5, "and keeps its rows");
    assert_eq!(library.sound.vectors().expect("reads"), None);

    sound_switch(&library, true, true);
    assert_eq!(pass(&idle, &go_on).read, 0, "paused: nothing is read");
    assert_eq!(
        library
            .sound
            .vectors()
            .expect("reads")
            .expect("paused still answers")
            .tracks
            .len(),
        5
    );
}

/// A new analysis version wipes nothing: the old version's rows keep
/// answering, and only they, until every track has a row at the new one;
/// then they are dropped. A read never mixes versions.
#[tokio::test]
async fn old_sound_rows_answer_until_the_new_version_covers_the_library() {
    use droppedneedle_library::sound::{ANALYSIS_VERSION, Pace, Sweep};

    let (_scratch, library, music) = bare_library("lib-sound-version").await;
    plant(&music, "Tone/LP/01.flac", "sound_44k_stereo.flac");
    plant(&music, "Tone/LP/02.flac", "sound_96k_mono.flac");
    plant(&music, "Gone/LP/01.flac", "sound_44k_stereo.flac");
    add_music_root(&library, &music).await;
    measure_loudness(&library);
    sound_switch(&library, true, false);
    let sound = library.sound.clone();
    let mut sweep = Sweep::default();
    let unpaced = Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    let mut engine = droppedneedle_sound::MusicnnEngine::new();
    let mut pass = |rest: &dyn Fn(std::time::Duration) -> bool| {
        sound
            .pass(
                &mut sweep,
                &mut engine,
                &unpaced,
                &|| false,
                &|| false,
                rest,
            )
            .expect("pass runs")
    };
    assert_eq!(pass(&|_: std::time::Duration| true).kept, 3);
    let db = library.scan_store.db();
    // A folder removed from the settings leaves its tracks indexed.
    let gone = library
        .scan_store
        .track_at("music", "Gone/LP/01.flac")
        .unwrap()
        .expect("track indexed");
    db.run_sql(&format!(
        "UPDATE local_tracks SET root_id = 'removed' WHERE id = '{gone}'; \
         DELETE FROM library_sound_analyses WHERE local_track_id = '{gone}'"
    ))
    .expect("its folder is removed");
    let old = ANALYSIS_VERSION - 1;
    db.run_sql(&format!(
        "UPDATE library_sound_analyses SET analysis_version = {old}, vector = zeroblob(800)"
    ))
    .expect("rows read as the old version");
    let read = || library.sound.vectors().expect("reads").expect("on");
    let is_old = |vectors: &droppedneedle_library::sound::SoundVectors| {
        vectors.analysis_version == old
            && vectors.tracks.len() == 2
            && vectors
                .tracks
                .iter()
                .all(|track| track.vector.iter().all(|value| *value == 0.0))
    };
    assert!(is_old(&read()), "the old rows answer");

    let half = pass(&|_: std::time::Duration| false);
    assert_eq!(half.kept, 1);
    assert!(
        is_old(&read()),
        "one new row does not cover the library: the old rows still answer"
    );

    let rest = pass(&|_: std::time::Duration| true);
    assert_eq!((rest.kept, rest.finished), (1, true));
    let vectors = read();
    assert_eq!(vectors.analysis_version, ANALYSIS_VERSION);
    assert_eq!(vectors.tracks.len(), 2);
    assert!(
        vectors
            .tracks
            .iter()
            .all(|track| track.vector.iter().any(|value| *value != 0.0)),
        "the new rows answer"
    );
    assert_eq!(
        db.query_i64(&format!(
            "SELECT COUNT(*) FROM library_sound_analyses WHERE analysis_version = {old}"
        ))
        .expect("count reads"),
        0,
        "the old rows are dropped, a removed folder's track not waited for"
    );
    let coverage = library.sound.status().expect("status reads").coverage;
    assert_eq!(
        (coverage.tracks, coverage.analysed, coverage.to_go()),
        (2, 2, 0),
        "a removed folder's track does not count"
    );

    // With no library folder named, a pass knows nothing about coverage:
    // old rows stay.
    db.run_sql(&format!(
        "UPDATE library_sound_analyses SET analysis_version = {old}, vector = zeroblob(800)"
    ))
    .expect("rows read as the old version");
    library
        .settings
        .store()
        .update_secret_blocking::<droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary, String, _>(
            |stored| {
                let mut settings = stored.into_inner();
                settings.library_roots.clear();
                Ok(settings)
            },
        )
        .expect("folders removed");
    library.core.refresh_registry();
    assert!(pass(&|_: std::time::Duration| true).finished);
    assert!(is_old(&read()), "no folder named: the old rows stay");
}

/// Switched to waiting while a file is read (someone starts playing
/// through a transcode), the pass stops inside that file: it leaves no row
/// for it, and the file read before keeps its row.
#[tokio::test]
async fn sound_analysis_stops_inside_a_file() {
    use droppedneedle_library::sound::{Pace, Sweep};

    let (_scratch, library, music) = bare_library("lib-sound-stop").await;
    plant(&music, "A/LP/01.flac", "sound_44k_stereo.flac");
    plant(&music, "B/LP/01.flac", "sound_44k_stereo.flac");
    add_music_root(&library, &music).await;
    measure_loudness(&library);
    sound_switch(&library, true, false);
    let unpaced = Pace {
        min_rest: std::time::Duration::ZERO,
        rest_per_spent: 0.0,
    };
    // Asked before a file and then during it: after the first file, the
    // check before the second answers no and every one inside it yes.
    let asked_since_rest = std::cell::Cell::new(None::<u32>);
    let busy = || match asked_since_rest.get() {
        Some(asked) => {
            asked_since_rest.set(Some(asked + 1));
            asked >= 1
        }
        None => false,
    };
    let report = library
        .sound
        .pass(
            &mut Sweep::default(),
            &mut droppedneedle_sound::MusicnnEngine::new(),
            &unpaced,
            &|| false,
            &busy,
            &|_| {
                asked_since_rest.set(Some(0));
                true
            },
        )
        .expect("pass runs");
    assert_eq!((report.read, report.kept), (1, 1));
    assert!(
        asked_since_rest.get().is_some_and(|asked| asked >= 2),
        "{asked_since_rest:?}"
    );
    assert_eq!(
        library
            .scan_store
            .db()
            .query_i64("SELECT COUNT(*) FROM library_sound_analyses")
            .expect("count reads"),
        1,
        "the file stopped inside has no row; the one before keeps its row"
    );
}

/// A publish is checked against its own rows, not the catalog counter: a
/// scan that only adds another album leaves a sealed preview good, and a
/// change to the previewed track's own row refuses it before anything is
/// recorded or staged.
#[tokio::test]
async fn a_publish_checks_its_own_rows() {
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::publish::session::PreviewItemInput;
    use droppedneedle_library::service::ServiceError;
    use droppedneedle_library::tags::{TagField, read_fields};

    let (scratch, library, music) = bare_library("lib-own-rows").await;
    let file = plant(&music, "album/01.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let track = library
        .scan_store
        .track_at("music", "album/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    approve_first_candidate(&library, &scratch.identify, &album).await;
    let counter = || {
        library
            .db
            .query_i64("SELECT value FROM library_catalog_revision WHERE singleton = 1")
            .expect("counter reads")
    };
    let preview = |date: &str| {
        library
            .publishing
            .plan_preview(
                PlanKind::SamePath,
                &album,
                vec![PreviewItemInput {
                    root_id: "music".to_owned(),
                    rel_path: "album/01.flac".to_owned(),
                    dest_rel: None,
                    managed_updates: [("date".to_owned(), vec![date.to_owned()])].into(),
                }],
            )
            .expect("preview seals")
    };

    // Another album arriving moves the counter, not this preview's rows.
    let sealed = preview("2001");
    plant(&music, "other/01.flac", "flac_full_01.flac");
    rescan(&library).await;
    assert!(
        library
            .scan_store
            .track_at("music", "other/01.flac")
            .unwrap()
            .is_some(),
        "the other album is indexed"
    );
    let after_scan = counter();
    library
        .publishing
        .apply_preview(&sealed.token, None)
        .expect("a scan of another album leaves the preview good");
    assert_eq!(
        read_fields(track_file(&file)).expect("fields read")[&TagField::Date],
        vec!["2001".to_owned()]
    );
    assert!(counter() > after_scan, "the commit still bumps the counter");

    // A change to the track's own row refuses the preview at the pregate.
    rescan(&library).await;
    let sealed = preview("2002");
    let bytes = std::fs::read(&file).expect("file reads");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .expect("file opens")
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
        .expect("mtime moves");
    rescan(&library).await;
    match library.publishing.apply_preview(&sealed.token, None) {
        Err(ServiceError::Conflict { message }) => {
            assert_eq!(message, format!("track {track} changed under the preview"));
        }
        Err(other) => panic!("expected a 409, got {other}"),
        Ok(_) => panic!("expected a 409, the preview applied"),
    }
    assert_eq!(
        library
            .db
            .query_i64(&format!(
                "SELECT COUNT(*) FROM library_publish_operations WHERE bundle_id = '{}'",
                sealed.bundle_id
            ))
            .expect("count reads"),
        0,
        "the pregate refuses before the operation is recorded"
    );
    assert_eq!(std::fs::read(&file).expect("file reads"), bytes);
}

/// A release document answers to its merged ids through their own rows,
/// and a refetch by the canonical id (no redirect, so no merged ids)
/// replaces every row and still answers to them.
#[tokio::test]
async fn release_documents_answer_to_merged_ids() {
    let (_scratch, library, _music) = bare_library("lib-merged-release").await;
    let store = &library.identify_store;
    let mut release = Release {
        id: "rel-new".to_owned(),
        title: "Merged".to_owned(),
        old_ids: vec!["REL-OLD".to_owned()],
        ..Release::default()
    };
    store
        .save_release(&release, droppedneedle_kernel::db::Lane::Background)
        .unwrap();
    release.title = "Refetched".to_owned();
    release.old_ids.clear();
    store
        .save_release(&release, droppedneedle_kernel::db::Lane::Background)
        .unwrap();
    for id in ["rel-new", "rel-old"] {
        let found = store.release(id, None).unwrap().expect("document found");
        assert_eq!(found.id, "rel-new");
        assert_eq!(found.title, "Refetched");
    }
    assert!(store.release("rel-other", None).unwrap().is_none());
}

/// Contribution journey through the real routes and the SQLite store:
/// draft, duplicate check, seeded editor, the release editor coming back
/// on the callback, verification, and the album linked.
#[tokio::test]
async fn library_contribution_seed_callback_verify_links_album() {
    use droppedneedle_library::contrib::models::{
        MusicBrainzVerifiedRelease, MusicBrainzVerifiedTrack,
    };

    const RELEASE: &str = "11111111-1111-4111-8111-111111111111";
    const GROUP: &str = "22222222-2222-4222-8222-222222222222";
    // Same title and artist, a different tracklist.
    const WRONG: &str = "44444444-4444-4444-8444-444444444444";
    const ARTIST_MBID: &str = "33333333-3333-4333-8333-333333333333";

    let rig = Rig::start("lib-contrib").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];

    // MusicBrainz as the verification worker will find it: one release
    // that shares the title but not the tracklist, and the right one.
    let release = |mbid: &str, titles: [&str; 2]| MusicBrainzVerifiedRelease {
        release_mbid: mbid.to_owned(),
        release_group_mbid: GROUP.to_owned(),
        title: "Test Album".to_owned(),
        artist_name: "Test Artist".to_owned(),
        artist_mbid: Some(ARTIST_MBID.to_owned()),
        tracks: titles
            .iter()
            .enumerate()
            .map(|(index, title)| MusicBrainzVerifiedTrack {
                title: (*title).to_owned(),
                position: index as i64 + 1,
                disc_number: 1,
                duration_seconds: Some(200.0),
                recording_mbid: Some(format!("{mbid}-rec-{index}")),
                release_track_mbid: Some(format!("{mbid}-track-{index}")),
            })
            .collect(),
        ..Default::default()
    };
    let providers = &rig.contrib;
    providers.musicbrainz.insert_verification(
        WRONG,
        Ok(Some(release(
            WRONG,
            ["Somebody Else", "Another Tune Entirely"],
        ))),
    );
    providers.musicbrainz.insert_verification(
        RELEASE,
        Ok(Some(release(RELEASE, ["First Song", "Second Song"]))),
    );

    // One indexed two-track album, as a scan leaves it.
    let db = app.db();
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('artist-1', 'Test Artist', 'test artist', 'person', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_id, year, grouping_source, created_at, updated_at) \
         VALUES ('album-1', 'music', 'k', 'Test Album', 'test album', 'Test Artist', \
         'artist-1', 2024, 'automatic', 1, 1);",
    )
    .await;
    for (id, number, title) in [("t1", 1, "First Song"), ("t2", 2, "Second Song")] {
        app.seed_with(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, tag_revision, title, \
             title_folded, artist_name, album_title, album_title_folded, track_number, \
             duration_seconds, duration_measured, file_format, ingest_source, imported_at, \
             membership_source) \
             VALUES (?1, 'album-1', 'music', ?2, ?2, ?1, 1, 1, ?1, ?1, ?3, lower(?3), \
             'Test Artist', 'Test Album', 'test album', ?4, 200.0, 1, 'flac', 'scan', 1, \
             'automatic')",
            rusqlite::params![id, format!("album/{id}.flac"), title, number],
        )
        .await;
    }

    let (status, created) = app
        .call(
            "POST",
            "/api/v3/library/albums/album-1/contributions",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["state"], json!("draft"));
    let id = created["id"].as_str().expect("contribution id").to_owned();
    // The album view carries the open contribution for the album page.
    let (status, album) = app
        .call("GET", "/api/v3/library/albums/album-1", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{album}");
    assert_eq!(album["contribution_id"], json!(id));
    assert_eq!(album["contribution_state"], json!("draft"));
    let (status, ready) = app.call("PUT",
        &format!("/api/v3/library/contributions/{id}/draft"),
        &headers,
        Some(json!({"expected_row_revision": created["row_revision"], "draft": created["draft"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], json!("ready"));

    // A stale revision answers with a code, a sentence and an action.
    let (status, stale) = app
        .call(
            "POST",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/duplicates"),
            &headers,
            Some(json!({"expected_row_revision": created["row_revision"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], json!("CONTRIBUTION_CHANGED"));
    assert!(stale["error"]["details"]["action"].is_string());

    let (status, checked) = app
        .call(
            "POST",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/duplicates"),
            &headers,
            Some(json!({"expected_row_revision": ready["row_revision"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["state"], json!("ready"));

    let (status, seed) = app
        .call(
            "POST",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/seed"),
            &headers,
            Some(json!({"expected_row_revision": checked["row_revision"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{seed}");
    let redirect = seed["fields"]
        .as_array()
        .expect("seed fields")
        .iter()
        .find(|field| field["name"] == json!("redirect_uri"))
        .and_then(|field| field["value"].as_str())
        .expect("redirect uri")
        .to_owned();
    let token = redirect
        .strip_prefix("http://test.local/api/v3/library/contributions/musicbrainz/callback?token=")
        .expect("callback points at this server")
        .to_owned();

    // The editor sends the browser back, signed out.
    let back = format!(
        "/api/v3/library/contributions/musicbrainz/callback?token={token}&release_mbid={WRONG}"
    );
    let (status, answer, _) = app.raw("GET", &back, &[], None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        answer["location"],
        format!("/library/contributions/{id}?musicbrainz=returned").as_str()
    );
    let (_, reused, _) = app.raw("GET", &back, &[], None).await;
    assert_eq!(reused["location"], "/library?musicbrainz=callback-error");

    // The returned release does not fit: the matcher refuses it and says
    // why.
    let contribution = format!("/api/v3/library/contributions/{id}");
    let verified = || async {
        app.until(
            "the verification worker settles the contribution",
            || async {
                let (status, body) = app
                    .call_through_busy("GET", &contribution, &headers, None)
                    .await;
                assert_eq!(status, StatusCode::OK, "{body}");
                (body["state"] != json!("verifying")).then_some(())
            },
        )
        .await;
    };
    verified().await;

    let (status, review) = app
        .call(
            "GET",
            &format!("/api/v3/library/contributions/{id}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("needs_review"));
    assert_eq!(
        review["review_reason"]["code"],
        json!("ATTACHMENT_WEAK_FIT")
    );
    assert!(review["review_reason"]["action"].is_string());

    // The curator records the right release; it fits and links.
    let (status, verifying) = app
        .call(
            "PUT",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/result"),
            &headers,
            Some(json!({
                "expected_row_revision": review["row_revision"],
                "release_id_or_url": RELEASE,
                "replace_existing_result": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{verifying}");
    assert_eq!(verifying["state"], json!("verifying"));
    verified().await;
    let (status, linked) = app
        .call(
            "GET",
            &format!("/api/v3/library/contributions/{id}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["state"], json!("linked"));
    let identity: (String, String, String) = db
        .query_row(
            "SELECT release_mbid, release_group_mbid, decision_source \
             FROM local_album_external_identities WHERE local_album_id = 'album-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("album identity committed");
    assert_eq!(identity, (RELEASE.into(), GROUP.into(), "manual".into()));
    let artist: String = db
        .query_row(
            "SELECT provider_artist_id FROM local_artist_external_identities \
             WHERE local_artist_id = 'artist-1'",
            [],
            |row| row.get(0),
        )
        .expect("artist identity committed");
    assert_eq!(artist, ARTIST_MBID);
    // Every file took its track on the release.
    let tracks: Vec<(String, String, String, i64, i64)> = db
        .prepare(
            "SELECT local_track_id, recording_mbid, release_track_mbid, medium_position, \
             release_track_position FROM local_track_external_identities \
             WHERE decision_source = 'manual' ORDER BY local_track_id",
        )
        .expect("query prepares")
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("query runs")
        .collect::<Result<_, _>>()
        .expect("rows read");
    assert_eq!(
        tracks,
        vec![
            (
                "t1".into(),
                format!("{RELEASE}-rec-0"),
                format!("{RELEASE}-track-0"),
                1,
                1
            ),
            (
                "t2".into(),
                format!("{RELEASE}-rec-1"),
                format!("{RELEASE}-track-1"),
                1,
                2
            ),
        ]
    );
    rig.stop().await;
}

fn track_row(db: &Path, track_id: &str) -> TrackRow {
    let conn = droppedneedle_kernel::db::open_connection(db).expect("db opens");
    conn.query_row(
        "SELECT recording_mbid, release_mbid, release_track_mbid, medium_position, \
         release_track_position, decision_source FROM local_track_external_identities \
         WHERE local_track_id = ?1",
        [track_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )
    .expect("track identity row")
}

/// An automatic edition undone to review through the HTTP route: stale
/// revisions are refused, a curator's track row is untouched, and the
/// automatic one returns to its earlier release.
#[tokio::test]
async fn library_journey_undo_automatic_edition() {
    use droppedneedle_library::edition::decisions::live_automatic_edition_undo;

    let rig = Rig::start("lib-operations").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-r/01.flac", "flac_full_01.flac");
    plant(&music, "album-r/02.flac", "flac_full_02.flac");
    // Identification waits until the journey has seeded the album's
    // track rows and scripted MusicBrainz for it.
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_id = {
        rig.scan_store
            .track_at("music", "album-r/01.flac")
            .unwrap()
            .expect("track indexed")
    };
    let album = track_album(app, &headers, &track_id).await;
    let release = tagged_release(&rig.identify_store, &album);
    let (manual_track, auto_track) = {
        let facts = rig
            .identify_store
            .album_facts(&album)
            .unwrap()
            .expect("facts");
        (
            facts.tracks[0].local_track_id.clone(),
            facts.tracks[1].local_track_id.clone(),
        )
    };
    // Before the automatic pass: a curator's track row, and an automatic
    // row placed on an earlier release.
    let manual_row: TrackRow = (
        "manual-recording".to_owned(),
        None,
        None,
        None,
        None,
        "manual".to_owned(),
    );
    let prior_auto_row: TrackRow = (
        release.tracks[1].recording_id.clone(),
        Some("prior-release".to_owned()),
        Some("prior-release-track".to_owned()),
        Some(1),
        Some(7),
        "automatic".to_owned(),
    );
    {
        for (track, row) in [(&manual_track, &manual_row), (&auto_track, &prior_auto_row)] {
            app.seed_with(
                "INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, medium_position, \
                 release_track_position, decision_source, selected_at, row_revision) \
                 VALUES (?1, 'musicbrainz', ?2, ?3, ?4, ?5, ?6, ?7, 1.0, 3)",
                rusqlite::params![track, row.0, row.1, row.2, row.3, row.4, row.5],
            )
            .await;
        }
    }
    rig.identify.set_recall(RecallResult {
        releases: vec![release.clone()],
        ..RecallResult::default()
    });

    // The scan-queued attempt seals the exact edition automatically.
    rig.release_identification();
    rig.identified(&album, 1).await;
    let sealed = rig
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("sealed");
    assert_eq!(sealed.release_mbid.as_deref(), Some(release.id.as_str()));
    assert_eq!(
        track_row(&app.config.library_db_path, &manual_track),
        manual_row
    );
    assert_eq!(
        track_row(&app.config.library_db_path, &auto_track)
            .1
            .as_deref(),
        Some(release.id.as_str())
    );

    // A restart's scan places files by their own ids at its end, but never
    // over the curator's row on an album the app matched.
    let rig = rig.restart().await;
    let app = &rig.app;
    let scripted = &rig.identify;
    app.until("the restart's scan ends", || async {
        let ended: i64 = app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM library_scan_runs WHERE trigger = 'startup_resume' \
                 AND terminal_at IS NOT NULL AND next_end_pass IS NULL",
                [],
                |row| row.get(0),
            )
            .expect("runs read");
        (ended > 0).then_some(())
    })
    .await;
    assert_eq!(
        track_row(&app.config.library_db_path, &manual_track),
        manual_row
    );

    // Undo needs the revisions the acceptance left; stale ones are refused.
    let (album_revision, identity_revision) = live_automatic_edition_undo(&app.db(), &album)
        .expect("undo reads")
        .expect("undo is live");
    let undo = format!("/api/v3/library/albums/{album}/undo-automatic-edition");
    let stale = json!({
        "expected_album_revision": album_revision,
        "expected_identity_revision": identity_revision + 1,
    });
    let fresh = json!({
        "expected_album_revision": album_revision,
        "expected_identity_revision": identity_revision,
    });
    let (status, body) = app.call("POST", &undo, &headers, Some(stale)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));
    let (status, body) = app.call("POST", &undo, &headers, Some(fresh.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], json!("cleared_to_review"));
    assert!(rig.identify_store.album_identity(&album).unwrap().is_none());
    // The curator's track row was never touched; the automatic one is back
    // on its earlier release, disc, and position.
    assert_eq!(
        track_row(&app.config.library_db_path, &manual_track),
        manual_row
    );
    assert_eq!(
        track_row(&app.config.library_db_path, &auto_track),
        prior_auto_row
    );
    let reviews = format!("/api/v3/library/reviews?album_id={album}");
    let (_, body) = app.call("GET", &reviews, &headers, None).await;
    assert_eq!(
        body["items"][0]["reason_code"],
        json!("AUTOMATIC_EDITION_CLEARED_TO_REVIEW")
    );
    let review = body["items"][0]["id"]
        .as_str()
        .expect("review id")
        .to_owned();
    let revision = body["items"][0]["row_revision"].clone();
    let (status, _) = app.call("POST", &undo, &headers, Some(fresh)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "an undo is used once");

    // A change to the files does not bring the undone match back:
    // identification leaves the album alone and asks MusicBrainz nothing.
    let recalls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let recalls = recalls.clone();
        let release = release.clone();
        scripted.recall_from(move |_| {
            recalls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            RecallResult {
                releases: vec![release.clone()],
                ..RecallResult::default()
            }
        });
    }
    let flag_and_reviews = || -> (String, i64, i64) {
        app.db()
            .query_row(
                "SELECT state || ':' || reason_code, updated_at, \
                 (SELECT COUNT(*) FROM library_identify_reviews WHERE local_album_id = ?1) \
                 FROM library_album_match_state WHERE local_album_id = ?1",
                [&album],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the album is flagged")
    };
    let before = flag_and_reviews();
    assert_eq!(before.0, "unmatched:AUTOMATIC_EDITION_UNDONE");
    {
        use droppedneedle_library::tags::TagField;
        use droppedneedle_library::tags::save::TagEdit;
        use droppedneedle_library::test_support::save_tags;
        save_tags(
            &music.join("album-r/01.flac"),
            &[TagEdit::verbatim(
                TagField::Genre,
                vec!["Edited".to_owned()],
            )],
        )
        .expect("retagged outside the app");
    }
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album}/rescan"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run_id = body["run_id"].as_str().expect("rescan run id").to_owned();
    app.until("the rescan ends", || async {
        let ended: i64 = app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM library_scan_runs WHERE id = ?1 \
                 AND terminal_at IS NOT NULL AND next_end_pass IS NULL",
                [&run_id],
                |row| row.get(0),
            )
            .expect("runs read");
        (ended == 1).then_some(())
    })
    .await;
    rig.identified(&album, 0).await;
    assert!(rig.identify_store.album_identity(&album).unwrap().is_none());
    assert_eq!(flag_and_reviews(), before, "flag and reviews as they were");
    assert_eq!(recalls.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Retrying the review identifies the album again, as a scan would,
    // and the job that asked for it finishes. The same request sent again
    // answers the job the first one started.
    let retry = json!({"expected_revision": revision, "idempotency_key": "retry-1"});
    let (status, job) = app
        .call(
            "POST",
            &format!("/api/v3/library/reviews/{review}/retry"),
            &headers,
            Some(retry.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["kind"], json!("explicit_reidentification"));
    let (status, again) = app
        .call(
            "POST",
            &format!("/api/v3/library/reviews/{review}/retry"),
            &headers,
            Some(retry),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["id"], job["id"]);
    rig.identified(&album, 1).await;
    let db = app.db();
    let identity: (Option<String>, String) = db
        .query_row(
            "SELECT release_mbid, decision_source FROM local_album_external_identities \
             WHERE local_album_id = ?1",
            [&album],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("identity sealed again");
    assert_eq!(identity, (Some(release.id.clone()), "automatic".to_owned()));
    let review_state = |id: &str| -> String {
        db.query_row(
            "SELECT state FROM library_identify_reviews WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .expect("review reads")
    };
    assert_eq!(review_state(&review), "dismissed");
    let job_id = job["id"].as_str().expect("job id");
    let ended: (String, Option<String>) = app
        .db()
        .query_row(
            "SELECT state, terminal_code FROM library_operation_jobs WHERE id = ?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("job reads");
    assert_eq!(
        ended,
        (
            "succeeded".to_owned(),
            Some("HANDED_TO_IDENTIFICATION".to_owned())
        )
    );
    let parked: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_operation_jobs \
             WHERE kind = 'explicit_reidentification' AND state = 'ready'",
            [],
            |row| row.get(0),
        )
        .expect("jobs read");
    assert_eq!(parked, 0, "no retry waits on a choice");

    // An edition someone chose is never retried: the review stays open.
    app.seed_with(
        "UPDATE local_album_external_identities SET decision_source = 'manual' \
         WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) \
         VALUES ('rev-chosen', ?1, 'EDITION_KEPT_OVER_CONFLICT', '[]', 'pending', 5, 5)",
        [&album],
    )
    .await;
    let (status, tally) = app
        .call(
            "POST",
            "/api/v3/library/reviews/retry-pending",
            &headers,
            Some(json!({"preview": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tally}");
    assert_eq!(tally["started"], json!(0), "{tally}");
    assert_eq!(
        tally["skipped"].as_array().map(Vec::len),
        Some(1),
        "{tally}"
    );
    assert_eq!(
        tally["skipped"][0]["reason"]["code"],
        json!("EDITION_IS_CHOSEN")
    );
    assert_eq!(tally["skipped"][0]["count"], json!(1));
    let retry_chosen = "/api/v3/library/reviews/rev-chosen/retry";
    let (status, body) = app
        .call(
            "POST",
            retry_chosen,
            &headers,
            Some(json!({"expected_revision": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("EDITION_IS_CHOSEN"));
    assert_eq!(review_state("rev-chosen"), "pending");

    // A folder that keeps its own tags, which DroppedNeedle manages, is
    // never looked up again, whatever was confirmed.
    let page = "/api/v3/settings/library-management";
    let (status, saved) = app.call("GET", page, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    settings
        .as_object_mut()
        .expect("settings")
        .remove("settings_revision");
    settings["root_assignments"] = json!([{
        "root_id": "music",
        "profile_id": droppedneedle_library::management::settings::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
        "enabled": true,
    }]);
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
        "UPDATE local_tracks SET applied_policy = 'local_metadata' WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    let (status, body) = app
        .call(
            "POST",
            retry_chosen,
            &headers,
            Some(json!({"confirm_local_metadata": true, "expected_revision": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("LOCAL_METADATA_MANAGED"));
    assert_eq!(review_state("rev-chosen"), "pending");

    rig.stop().await;
}

/// An unconfigured Local metadata folder (absent from `root_assignments`) is
/// not blocked as `LOCAL_METADATA_MANAGED`: one-off re-identification asks for
/// confirmation (`LOCAL_METADATA_NEEDS_CONFIRMATION`) and succeeds once confirmed.
#[tokio::test]
async fn unconfigured_local_metadata_folder_allows_one_off_reidentification() {
    let rig = Rig::start("lib-unconfigured-local-reid").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-local/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_id = rig
        .scan_store
        .track_at("music", "album-local/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track_id).await;

    // Confirm root "music" is absent from stored root_assignments.
    let (status, saved) = app
        .call("GET", "/api/v3/settings/library-management", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(
        saved["root_assignments"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["root_id"] != json!("music"))),
        "music root should be unconfigured in stored root_assignments: {saved}"
    );

    app.seed_with(
        "UPDATE local_tracks SET applied_policy = 'local_metadata' WHERE local_album_id = ?1",
        [&album],
    )
    .await;
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) \
         VALUES ('rev-local-unconf', ?1, 'NO_MATCH', '[]', 'pending', 5, 5)",
        [&album],
    )
    .await;

    let retry = "/api/v3/library/reviews/rev-local-unconf/retry";
    let (status, body) = app
        .call(
            "POST",
            retry,
            &headers,
            Some(json!({"confirm_local_metadata": false, "expected_revision": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["code"],
        json!("LOCAL_METADATA_NEEDS_CONFIRMATION")
    );

    let (status, job) = app
        .call(
            "POST",
            retry,
            &headers,
            Some(json!({"confirm_local_metadata": true, "expected_revision": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["kind"], json!("explicit_reidentification"));

    rig.stop().await;
}

/// Two "Low" records with music and no MusicBrainz evidence: listed as a
/// same-name group, opened, refused with a stale revision, then marked
/// distinct, after which the group stays gone.
#[tokio::test]
async fn artist_duplicate_groups_list_open_and_dismiss() {
    let rig = Rig::start("lib-reconcile").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    {
        for n in ["1", "2"] {
            app.seed(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES ('low-{n}', 'Low', 'low', 'group', {n}, {n});
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES ('album-{n}', 'root', 'g-{n}', 'Album {n}', 'album {n}', 'low-{n}', \
                 'manual', 0, 0);
                 INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
                 VALUES ('album-{n}', 0, 'low-{n}', 'primary');
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                 album_title, album_title_folded, file_format, ingest_source, imported_at, \
                 membership_source) VALUES ('track-{n}', 'album-{n}', 'root', '/m/{n}.flac', \
                 '{n}.flac', 'h{n}', 1, 0, 's', 'Song', 'song', 'Album {n}', 'album {n}', \
                 'flac', 'scan', 0, 'manual');"
            ))
            .await;
        }
    }

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/artists/duplicate-groups?search=lo",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let group = &body["items"][0];
    assert_eq!(group["state"], "same_name_only");
    assert_eq!(group["reason"]["code"], "NAME_MATCH_WITHOUT_PROVIDER_PROOF");
    let group_id = group["id"].as_str().expect("group id").to_owned();
    let path = format!("/api/v3/library/artists/duplicate-groups/{group_id}");

    let (status, detail) = app.call("GET", &path, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["releases"].as_array().map(Vec::len), Some(2));
    let revisions = detail["member_revisions"].clone();

    let dismiss = format!("{path}/dismiss");
    let stale = json!({"expected_member_revisions": {"low-1": 1, "low-2": 9}});
    let (status, body) = app.call("POST", &dismiss, &headers, Some(stale)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let fresh = json!({"expected_member_revisions": revisions});
    let (status, body) = app.call("POST", &dismiss, &headers, Some(fresh)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["dismissed_pairs"], 1);

    let (_, body) = app
        .call(
            "GET",
            "/api/v3/library/artists/reconciliation",
            &headers,
            None,
        )
        .await;
    assert_eq!(body["automatically_resolved_count"], 0, "{body}");
    assert_eq!(body["same_name_only_count"], 0, "{body}");
    let (status, _) = app.call("GET", &path, &headers, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.stop().await;
}

/// Tag `file` as the one track of `album` by `name`, with this sort name and
/// MusicBrainz artist id when given, on both sides, and no release ids.
fn tag_artist(file: &Path, album: &str, name: &str, sort: Option<&str>, id: Option<&str>) {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;
    let one = |value: &str| vec![value.to_owned()];
    let maybe = |value: Option<&str>| value.map(one).unwrap_or_default();
    let edits = vec![
        TagEdit::verbatim(TagField::Title, one(&format!("{album} 1"))),
        TagEdit::verbatim(TagField::TrackNumber, one("1")),
        TagEdit::verbatim(TagField::Album, one(album)),
        TagEdit::verbatim(TagField::Compilation, Vec::new()),
        TagEdit::verbatim(TagField::Artist, one(name)),
        TagEdit::verbatim(TagField::Artists, one(name)),
        TagEdit::verbatim(TagField::ArtistSort, maybe(sort)),
        TagEdit::verbatim(TagField::AlbumArtist, one(name)),
        TagEdit::verbatim(TagField::AlbumArtists, one(name)),
        TagEdit::verbatim(TagField::AlbumArtistSort, maybe(sort)),
        TagEdit::verbatim(TagField::MusicBrainzArtistId, maybe(id)),
        TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, maybe(id)),
        TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
        TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
        TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
    ];
    save_tags(file, &edits).expect("fixture tagged");
}

/// Two "Poppy"s whose files carry different MusicBrainz ids stay two
/// records. Their ids are asked about, and once MusicBrainz has answered,
/// the artist list shows each linked one its note. An artist no other
/// record shares a name with shows none.
#[tokio::test]
async fn namesakes_musicbrainz_tells_apart_stay_two() {
    use droppedneedle_library::identify::sources::ArtistAnswer;
    const X: &str = "aaaaaaaa-0000-4000-8000-0000000000a1";
    const Y: &str = "aaaaaaaa-0000-4000-8000-0000000000a2";
    const Z: &str = "aaaaaaaa-0000-4000-8000-0000000000a3";
    let rig = Rig::start("lib-namesakes").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    rig.hold_identification().await;
    let music = app.config.root_app_dir.join("music");
    for (folder, album, name, id) in [
        ("x", "Album X", "Poppy", X),
        ("y", "Album Y", "Poppy", Y),
        ("z", "Album Z", "Solo", Z),
    ] {
        let file = plant(&music, &format!("{folder}/01.flac"), "management_full.flac");
        tag_artist(&file, album, name, None, Some(id));
    }
    app.add_library_folder("music", &music).await;
    let db = app.db();
    let record = |id: &str| {
        texts(
            &db,
            &format!(
                "SELECT DISTINCT local_artist_id FROM local_track_artists WHERE artist_mbid = '{id}'"
            ),
        )
    };
    let (x, y, z) = (record(X), record(Y), record(Z));
    assert_eq!((x.len(), y.len(), z.len()), (1, 1, 1));
    assert_ne!(x, y, "MusicBrainz's ids keep the two apart");
    assert_eq!(
        texts(
            &db,
            "SELECT artist_mbid || ' ' || state FROM library_identify_artist_id_checks \
             ORDER BY artist_mbid"
        ),
        [format!("{X} pending"), format!("{Y} pending")],
        "the two ids are asked about"
    );
    for (artist, id) in [(&x[0], X), (&y[0], Y), (&z[0], Z)] {
        app.seed(&format!(
            "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
             provider_artist_id, decision_source, selected_at) \
             VALUES ('{artist}', 'musicbrainz', '{id}', 'manual', 1)"
        ))
        .await;
    }
    app.seed(&format!(
        "INSERT INTO library_identify_artist_id_checks (artist_mbid, state, nominated_at, \
         checked_at, disambiguation) VALUES ('{Z}', 'kept', 1, 2, 'a band')"
    ))
    .await;
    let note = |text: &str| ArtistAnswer::Current {
        disambiguation: Some(text.to_owned()),
    };
    rig.identify.set_artist(X, note("US singer"));
    rig.identify.set_artist(Y, note("Japanese singer"));
    rig.release_identification();
    app.until("MusicBrainz answered both ids", || {
        let done = texts(
            &db,
            "SELECT artist_mbid FROM library_identify_artist_id_checks WHERE state = 'kept' \
             AND disambiguation IS NOT NULL",
        )
        .len()
            == 3;
        async move { done.then_some(()) }
    })
    .await;

    let (status, body) = app
        .call("GET", "/api/v3/library/artists?limit=50", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut notes: Vec<(String, Value)> = body["items"]
        .as_array()
        .expect("artists")
        .iter()
        .map(|item| {
            (
                item["name"].as_str().unwrap_or_default().to_owned(),
                item["disambiguation"].clone(),
            )
        })
        .collect();
    notes.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_string().cmp(&b.1.to_string()))
    });
    assert_eq!(
        notes,
        [
            ("Poppy".to_owned(), json!("Japanese singer")),
            ("Poppy".to_owned(), json!("US singer")),
            ("Solo".to_owned(), Value::Null),
        ],
        "{body}"
    );
    rig.stop().await;
}

/// A join of three records of one name is undone by an admin: each record
/// gets back its songs, plays, favourites and ratings (a user who
/// favourited and rated two of them keeps both), a play made after the join
/// stays on the record kept, and they are marked distinct, so a rescan
/// keeps them apart. The old id opens its own record again, and a
/// second undo is refused.
#[tokio::test]
async fn an_undone_artist_join_splits_and_stays_split() {
    use droppedneedle_library::scan::naming::artist_key;
    let rig = Rig::start("lib-undo-join").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    let first = plant(&music, "a/01.flac", "management_full.flac");
    tag_artist(
        &first,
        "Album A",
        "Laura Marling",
        Some("Marling, Laura"),
        None,
    );
    app.add_library_folder("music", &music).await;
    let db = app.db();
    let one = |sql: &str| texts(&db, sql).into_iter().next().unwrap_or_default();
    let kept = one(
        "SELECT c.local_artist_id FROM local_track_artists c JOIN local_tracks t \
         ON t.id = c.local_track_id WHERE t.relative_path = 'a/01.flac'",
    );
    let twin = artist_key("laura marling", None);
    let third = artist_key("LAURA MARLING", None);
    app.seed(&format!(
        "INSERT INTO local_artists (id, display_name, folded_name, normalized_name, kind, \
         created_at, updated_at) VALUES ('{twin}', 'laura marling', 'laura marling', \
         'laura marling', 'group', 9999999999999, 9999999999999); \
         INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('fan', 'Fan', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('fan', 'artist', '{twin}', 7); \
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
         VALUES ('fan', 'artist', '{twin}', 4, 7); \
         INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
         artist_name, played_at) VALUES ('before', 'fan', '{twin}', 'Song', 'laura marling', 7); \
         INSERT INTO local_artists (id, display_name, folded_name, normalized_name, kind, \
         created_at, updated_at) VALUES ('{third}', 'LAURA MARLING', 'laura marling', \
         'laura marling', 'group', 9999999999999, 9999999999999); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('fan', 'artist', '{third}', 8); \
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
         VALUES ('fan', 'artist', '{third}', 2, 8);"
    ))
    .await;
    let second = plant(&music, "b/01.flac", "management_full.flac");
    tag_artist(&second, "Album B", "laura marling", None, None);
    let last = plant(&music, "c/01.flac", "management_full.flac");
    tag_artist(&last, "Album C", "LAURA MARLING", None, None);
    app.scan_library().await;
    let retired = format!(
        "SELECT COALESCE(retired_into_artist_id, '-') FROM local_artists WHERE id = '{twin}'"
    );
    assert_eq!(one(&retired), kept, "the twins joined");
    let retired_third = format!(
        "SELECT COALESCE(retired_into_artist_id, '-') FROM local_artists WHERE id = '{third}'"
    );
    assert_eq!(one(&retired_third), kept, "all three joined");
    app.seed(&format!(
        "INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
         artist_name, played_at) VALUES ('after', 'fan', '{kept}', 'Song', 'Laura Marling', 8);"
    ))
    .await;
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/artists/{twin}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["id"],
        json!(kept),
        "the old id opens the joined record"
    );

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/artists/duplicate-groups?state=resolved_automatically",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let group = &body["items"][0];
    assert_eq!(
        group["reason"]["code"], "AUTOMATIC_SAME_NAME_ARTISTS_JOINED",
        "{body}"
    );
    assert_eq!(group["can_undo"], true, "{body}");
    let undo = format!(
        "/api/v3/library/artists/duplicate-groups/{}/undo",
        group["id"].as_str().expect("group id")
    );
    let (status, body) = app.call("POST", &undo, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut restored: Vec<String> = body["restored_artist_ids"]
        .as_array()
        .expect("restored ids")
        .iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect();
    restored.sort_unstable();
    let mut expected = vec![twin.clone(), third.clone()];
    expected.sort_unstable();
    assert_eq!(restored, expected, "{body}");

    assert_eq!(one(&retired), "-", "the record is its own again");
    assert_eq!(
        one(&retired_third),
        "-",
        "the third record is its own again"
    );
    let on = |sql: &str, artist: &str| texts(&db, &sql.replace("{id}", artist));
    let credits = "SELECT t.relative_path FROM local_track_artists c JOIN local_tracks t \
                   ON t.id = c.local_track_id WHERE c.local_artist_id = '{id}' \
                   UNION ALL SELECT 'album ' || b.title FROM local_albums b \
                   WHERE b.album_artist_id = '{id}' ORDER BY 1";
    assert_eq!(on(credits, &twin), ["album Album B", "b/01.flac"]);
    assert_eq!(on(credits, &third), ["album Album C", "c/01.flac"]);
    assert_eq!(on(credits, &kept), ["a/01.flac", "album Album A"]);
    let plays = "SELECT id FROM library_play_history WHERE local_artist_id = '{id}' ORDER BY id";
    assert_eq!(on(plays, &twin), ["before"]);
    assert_eq!(on(plays, &kept), ["after"], "a later play stays");
    let stars = "SELECT user_id || ' ' || created_at FROM catalog_user_favorites \
                 WHERE item_kind = 'artist' AND item_id = '{id}' \
                 UNION ALL SELECT user_id || ' rated ' || rating FROM catalog_user_ratings \
                 WHERE item_kind = 'artist' AND item_id = '{id}' ORDER BY 1";
    assert_eq!(on(stars, &twin), ["fan 7", "fan rated 4"]);
    assert_eq!(on(stars, &third), ["fan 8", "fan rated 2"]);
    assert!(on(stars, &kept).is_empty(), "the join's copies are gone");
    assert_eq!(
        one(&format!(
            "SELECT CAST(COUNT(*) AS TEXT) FROM library_artist_reconciliation_dismissals \
             WHERE reason_code = 'UNDONE_JOIN' AND '{kept}' IN (left_artist_id, right_artist_id) \
             AND '{twin}' IN (left_artist_id, right_artist_id)"
        )),
        "1",
        "marked distinct"
    );
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/artists/{twin}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], json!(twin), "the old id opens its own record");

    app.scan_library().await;
    assert_eq!(one(&retired), "-", "a rescan keeps them apart");
    let (status, body) = app.call("POST", &undo, &headers, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ARTIST_JOIN_UNDONE", "{body}");
    rig.stop().await;
}

/// Handing back a chosen edition clears any stale `CHOSEN_EDITION_*` match
/// state (restorable via Undo) and gates the automatic retry lookup on
/// `retry_gate`: `LocalMetadata` and `Excluded` albums still succeed in
/// releasing the manual pin while queueing zero MB identify jobs, whereas
/// `Automatic` albums clear the flag and enqueue a manual retry.
#[tokio::test]
async fn hand_back_clears_chosen_flag_and_respects_retry_gate() {
    let rig = Rig::start("lib-hand-back-gate").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-local/01.flac", "flac_full_01.flac");
    plant(&music, "album-excl/01.flac", "flac_full_02.flac");
    plant(&music, "album-auto/01.flac", "management_full.flac");

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;

    let album_for = |rel: &str| {
        let track_id = rig
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed");
        let conn = app.db();
        conn.query_row(
            "SELECT local_album_id FROM local_tracks WHERE id = ?1",
            [&track_id],
            |row| row.get::<_, String>(0),
        )
        .expect("album id")
    };
    let album_local = album_for("album-local/01.flac");
    let album_excl = album_for("album-excl/01.flac");
    let album_auto = album_for("album-auto/01.flac");
    assert_ne!(album_local, album_excl);
    assert_ne!(album_local, album_auto);

    let seed_pinned_with_flag = |album_id: &str, policy: &str| {
        let conn =
            droppedneedle_kernel::db::open_connection(&app.config.library_db_path).expect("rw db");
        conn.execute_batch(&format!(
            "DELETE FROM library_identify_jobs WHERE local_album_id = '{album_id}'; \
             UPDATE local_tracks SET applied_policy = '{policy}' WHERE local_album_id = '{album_id}'; \
             DELETE FROM local_album_external_identities WHERE local_album_id = '{album_id}'; \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
              release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
              VALUES ('{album_id}', 'musicbrainz', '11111111-1111-4111-8111-111111111111', \
              '22222222-2222-4222-8222-222222222222', 'manual', 1000, 3); \
             INSERT OR REPLACE INTO library_album_match_state \
              (local_album_id, state, reason_code, release_mbid, candidates_json, updated_at) \
              VALUES ('{album_id}', 'unmatched', 'CHOSEN_EDITION_FITS_NO_FILE', \
              '22222222-2222-4222-8222-222222222222', '[]', 1000);"
        ))
        .expect("seed pinned album");
    };

    seed_pinned_with_flag(&album_local, "local_metadata");
    seed_pinned_with_flag(&album_excl, "excluded");
    seed_pinned_with_flag(&album_auto, "automatic");

    let flag_of = |album_id: &str| -> Option<String> {
        let conn = app.db();
        conn.query_row(
            "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
            [album_id],
            |row| row.get(0),
        )
        .ok()
    };
    let jobs_of = |album_id: &str| -> i64 {
        let conn = app.db();
        conn.query_row(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = ?1",
            [album_id],
            |row| row.get(0),
        )
        .expect("jobs count")
    };
    let source_of = |album_id: &str| -> Option<String> {
        let conn = app.db();
        conn.query_row(
            "SELECT decision_source FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = 'musicbrainz'",
            [album_id],
            |row| row.get(0),
        )
        .ok()
    };

    // 1. LocalMetadata: hand-back succeeds, clears CHOSEN_EDITION_FITS_NO_FILE,
    //    drops pin to automatic, queues 0 MB jobs; undo restores pin + flag.
    let (status, body) = app
        .call(
            "DELETE",
            &format!("/api/v3/library/albums/{album_local}/edition?expected_identity_revision=3"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "local_metadata hand-back: {body}");
    assert_eq!(source_of(&album_local).as_deref(), Some("automatic"));
    assert_eq!(
        flag_of(&album_local),
        None,
        "hand-back must clear CHOSEN_EDITION_FITS_NO_FILE"
    );
    assert_eq!(
        jobs_of(&album_local),
        0,
        "LocalMetadata hand-back must not queue MB retry"
    );

    let rev_after: i64 = app
        .db()
        .query_row(
            "SELECT row_revision FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = 'musicbrainz'",
            [&album_local],
            |row| row.get(0),
        )
        .expect("identity rev");
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album_local}/edition/undo"),
            &headers,
            Some(json!({ "expected_identity_revision": rev_after })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "undo restores pin + flag: {body}");
    assert_eq!(source_of(&album_local).as_deref(), Some("manual"));
    assert_eq!(
        flag_of(&album_local).as_deref(),
        Some("CHOSEN_EDITION_FITS_NO_FILE"),
        "choice::undo must restore CHOSEN_EDITION_FITS_NO_FILE"
    );

    // 2. Excluded: hand-back succeeds, clears flag, queues 0 MB jobs.
    let (status, body) = app
        .call(
            "DELETE",
            &format!("/api/v3/library/albums/{album_excl}/edition?expected_identity_revision=3"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "excluded hand-back: {body}");
    assert_eq!(source_of(&album_excl).as_deref(), Some("automatic"));
    assert_eq!(flag_of(&album_excl), None);
    assert_eq!(
        jobs_of(&album_excl),
        0,
        "Excluded hand-back must not queue MB retry"
    );

    // 3. Automatic: hand-back succeeds, clears flag, AND queues a manual retry job.
    let (status, body) = app
        .call(
            "DELETE",
            &format!("/api/v3/library/albums/{album_auto}/edition?expected_identity_revision=3"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "automatic hand-back: {body}");
    assert_eq!(source_of(&album_auto).as_deref(), Some("automatic"));
    assert_eq!(flag_of(&album_auto), None);
    assert_eq!(
        jobs_of(&album_auto),
        1,
        "Automatic hand-back must queue retry job"
    );

    rig.stop().await;
}

/// An automatic-edition undo remains live after an unrelated edit bumps
/// `local_albums.row_revision`: `live_automatic_edition_undo` reports the
/// current album revision, a stale `expected_album_revision` still returns
/// 409 `STALE_REVISION`, and the current album revision succeeds.
#[tokio::test]
async fn undo_automatic_survives_unrelated_album_revision_bump() {
    use droppedneedle_library::edition::decisions::live_automatic_edition_undo;

    let rig = Rig::start("lib-undo-auto-rev-bump").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-u/01.flac", "flac_full_01.flac");
    plant(&music, "album-u/02.flac", "flac_full_02.flac");

    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track_id = rig
        .scan_store
        .track_at("music", "album-u/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = track_album(app, &headers, &track_id).await;
    let release = tagged_release(&rig.identify_store, &album);
    rig.identify.set_recall(RecallResult {
        releases: vec![release],
        ..RecallResult::default()
    });
    rig.release_identification();
    rig.identified(&album, 1).await;

    let (orig_album_rev, identity_rev) = live_automatic_edition_undo(&app.db(), &album)
        .expect("undo reads")
        .expect("undo live before unrelated edit");

    // Simulate an unrelated album edit (e.g. grouping lock toggle / metadata edit)
    // bumping `local_albums.row_revision`.
    app.seed_with(
        "UPDATE local_albums SET grouping_locked = 1, row_revision = row_revision + 1 \
         WHERE id = ?1",
        rusqlite::params![&album],
    )
    .await;
    let bumped_album_rev = orig_album_rev + 1;

    let live_after = live_automatic_edition_undo(&app.db(), &album).expect("undo reads");
    assert_eq!(
        live_after,
        Some((bumped_album_rev, identity_rev)),
        "live_automatic_edition_undo must return the current album row_revision after unrelated edit"
    );

    let undo = format!("/api/v3/library/albums/{album}/undo-automatic-edition");
    // Stale album revision is still rejected with 409 STALE_REVISION.
    let (status, body) = app
        .call(
            "POST",
            &undo,
            &headers,
            Some(json!({
                "expected_album_revision": orig_album_rev,
                "expected_identity_revision": identity_rev,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale album rev: {body}");
    assert_eq!(body["error"]["code"], json!("STALE_REVISION"));

    // Current bumped album revision succeeds.
    let (status, body) = app
        .call(
            "POST",
            &undo,
            &headers,
            Some(json!({
                "expected_album_revision": bumped_album_rev,
                "expected_identity_revision": identity_rev,
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "bumped album rev must succeed: {body}"
    );
    assert_eq!(body["outcome"], json!("cleared_to_review"));
    assert!(rig.identify_store.album_identity(&album).unwrap().is_none());

    rig.stop().await;
}
