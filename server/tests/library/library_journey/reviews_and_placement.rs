use super::helpers::*;

/// The review list settles a review every way a person can: list and read
/// it, take the album's files out and put them back, and a settled review
/// refuses another decision.
#[tokio::test]
async fn library_journey_review_exclude_restore_dismiss() {
    let rig = Rig::start("lib-reviews").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-v/01.flac", "flac_full_01.flac");
    plant(&music, "album-v/02.flac", "flac_full_02.flac");
    // Nothing is scripted at MusicBrainz, so identification is held: the
    // journey is about what a person does with the album.
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-v/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let conn = app.db();
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) \
         VALUES ('rev-1', ?1, 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1)",
        [&album],
    )
    .await;
    let availability = |conn: &rusqlite::Connection| -> Vec<String> {
        let mut statement = conn
            .prepare("SELECT availability FROM local_tracks WHERE local_album_id = ?1")
            .expect("prepare");
        statement
            .query_map([&album], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };

    // The list needs no album id and explains the review in plain words.
    let (status, body) = app
        .call("GET", "/api/v3/library/reviews", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["items"][0]["id"], json!("rev-1"));
    assert!(body["items"][0]["reason"]["action"].as_str().is_some());
    let (status, body) = app
        .call("GET", "/api/v3/library/reviews/rev-1", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!(album));
    assert_eq!(body["row_revision"], json!(1));

    // Exclude takes the files out; nothing is deleted.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/rev-1/exclude",
            &headers,
            Some(json!({"expected_revision": 1})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("excluded"));
    assert_eq!(body["row_revision"], json!(2));
    assert!(availability(&conn).iter().all(|value| value == "excluded"));
    assert!(music.join("album-v/01.flac").exists());

    // A settled review takes no other decision.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/rev-1/dismiss",
            &headers,
            Some(json!({"expected_revision": 2})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("REVIEW_SETTLED"));

    // Restore puts the files back and closes the review.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/rev-1/restore",
            &headers,
            Some(json!({"expected_revision": 2})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("dismissed"));
    assert!(availability(&conn).iter().all(|value| value == "indexed"));
    let (_, body) = app
        .call("GET", "/api/v3/library/reviews", &headers, None)
        .await;
    assert_eq!(body["total"], json!(0), "nothing pending");
    let (_, body) = app
        .call("GET", "/api/v3/library/reviews?state=all", &headers, None)
        .await;
    assert_eq!(body["total"], json!(1));
    // The resolved view holds the dismissed review, and every view's count
    // comes with any page.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/reviews?state=resolved&sort=reason",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(1));
    assert_eq!(body["state_counts"]["dismissed"], json!(1));
    assert_eq!(body["state_counts"]["pending"], json!(0));

    // A bulk keep-as-tagged previews first, and applies only that preview.
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) \
         VALUES ('rev-2', ?1, 'EDITION_CLEARED_CONFLICT', '[]', 'pending', 2, 2)",
        [&album],
    )
    .await;
    let selection = json!({"action": "keep_tagged", "filter": {"root_id": "music"}});
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["eligible"], json!(1));
    // A token is good only for the person who previewed, and only as it
    // was issued: another curator's preview of the same change, or the
    // admin's own token altered, does not apply.
    let curator = app.login_user("cura").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", curator.user_id),
            &headers,
            Some(json!({"role": "trusted"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, theirs) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-preview",
            &[("authorization", curator.authorization.as_str())],
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    let token = preview["preview_token"].as_str().expect("token");
    let last = if token.ends_with('0') { "1" } else { "0" };
    let altered = format!("{}{last}", &token[..token.len() - 1]);
    for refused in [theirs["preview_token"].clone(), json!(altered)] {
        let mut stale = selection.clone();
        stale["preview_token"] = refused;
        let (status, body) = app
            .call(
                "POST",
                "/api/v3/library/reviews/bulk-apply",
                &headers,
                Some(stale),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], json!("REVIEW_SELECTION_CHANGED"));
    }
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-apply",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["queued"], json!(1));
    app.until("the bulk keep settles its review", || async {
        let (_, body) = app
            .call("GET", "/api/v3/library/reviews/rev-2", &headers, None)
            .await;
        (body["state"] == json!("rejected")).then_some(())
    })
    .await;

    // A bulk accept never replaces an edition someone picked by hand.
    app.seed_with(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at) \
         VALUES (?1, 'musicbrainz', 'rg-pinned', 'manual', 1.0)",
        [&album],
    )
    .await;
    let candidates = json!([{
        "candidate_key": "rg-other:", "release_group_mbid": "rg-other", "release_mbid": null,
        "album_title": "Other", "album_artist_name": "Someone", "track_evidence": [],
        "score": 0.9, "reason_code": "WEAK_MATCH"
    }]);
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) \
         VALUES ('rev-3', ?1, 'WEAK_MATCH', ?2, 'pending', 3, 3)",
        rusqlite::params![album, candidates.to_string()],
    )
    .await;
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-preview",
            &headers,
            Some(json!({"action": "accept", "filter": {}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["eligible"], json!(0));
    assert_eq!(
        preview["skipped"][0]["reason"]["code"],
        json!("REVIEW_ALBUM_PINNED")
    );
    rig.stop().await;
}

/// A bulk keep over the 30 reviews of one reason is one review job, not 30
/// changes in one request: a pause holds it between reviews, a resume
/// finishes it, and each of them ends kept as tagged while the reviews of
/// another reason stay open. A retry scoped to one sub-folder
/// rule is one job over that folder's albums only. The operations loop is
/// stopped so the journey takes each step itself.
#[tokio::test]
async fn bulk_review_changes_and_folder_retries_run_as_one_pausable_job() {
    use droppedneedle_library::reviews::service::ReviewStep;

    let rig = Rig::start("lib-review-jobs").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "inside/01.flac", "flac_full_01.flac");
    plant(&music, "outside/01.flac", "flac_cjk_01.flac");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let album_at = |relative: &str| {
        let track = rig
            .scan_store
            .track_at("music", relative)
            .unwrap()
            .expect("track indexed");
        rig.scan_store
            .album_for_track(&track)
            .unwrap()
            .expect("album")
    };
    let (inside, outside) = (album_at("inside/01.flac"), album_at("outside/01.flac"));
    assert_ne!(inside, outside);
    app.state()
        .jobs
        .supervisor()
        .cancel(
            droppedneedle_library::jobs::worker::JOB_NAME,
            std::time::Duration::from_secs(5),
        )
        .await;
    let ops = app.state().library_services.operations.clone();
    let step = || {
        let ops = ops.clone();
        async move {
            tokio::task::spawn_blocking(move || ops.run_review_step("journey"))
                .await
                .expect("step joins")
                .expect("step runs")
        }
    };
    let db = app.db();
    let file = |id: String, album: String| {
        app.seed_with(
            "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
             candidates_json, state, created_at, updated_at) \
             VALUES (?1, ?2, 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1)",
            [id, album],
        )
    };
    let states = || -> Vec<(String, i64)> {
        db.prepare("SELECT state, COUNT(*) FROM library_identify_reviews GROUP BY state")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    for n in 0..30 {
        file(format!("keep-{n:02}"), inside.clone()).await;
    }
    // Two reviews of another reason, which a bulk change of one reason
    // leaves alone.
    for n in 0..2 {
        app.seed_with(
            "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
             candidates_json, state, created_at, updated_at) \
             VALUES (?1, ?2, 'EDITION_CLEARED_CONFLICT', '[]', 'pending', 1, 1)",
            [format!("other-{n}"), outside.clone()],
        )
        .await;
    }

    let selection = json!({
        "action": "keep_tagged",
        "filter": {"reason_code": "AUTOMATIC_EDITION_CLEARED_TO_REVIEW"}
    });
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["eligible"], json!(30));
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-apply",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["queued"], json!(30));
    assert_eq!(body["job"]["kind"], json!("bulk_review_apply"));
    assert_eq!(body["job"]["state"], json!("queued"));
    let job_id = body["job"]["id"].as_str().expect("job id").to_owned();
    assert_eq!(states(), vec![("pending".to_owned(), 32)], "nothing yet");

    for _ in 0..10 {
        assert!(matches!(step().await, ReviewStep::Worked(_)));
    }
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/reviews/jobs/{job_id}/control"),
            &headers,
            Some(json!({"control": "pause"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["control_request"], json!("pause"));
    let ReviewStep::Ended(paused) = step().await else {
        panic!("the pause is honoured before the next review");
    };
    assert_eq!(paused.state.as_str(), "paused");
    assert!(
        matches!(step().await, ReviewStep::Idle),
        "a paused job waits"
    );
    assert_eq!(
        states(),
        vec![("pending".to_owned(), 22), ("rejected".to_owned(), 10)]
    );
    let (status, body) = app
        .call("GET", "/api/v3/library/reviews/jobs", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["jobs"][0]["id"], json!(job_id));
    assert_eq!(body["jobs"][0]["action"], json!("keep_tagged"));
    assert_eq!(body["jobs"][0]["state"], json!("paused"));
    assert_eq!(body["jobs"][0]["completed_count"], json!(10));

    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/reviews/jobs/{job_id}/control"),
            &headers,
            Some(json!({"control": "resume"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let finished = loop {
        match step().await {
            ReviewStep::Worked(_) => {}
            ReviewStep::Ended(job) => break job,
            ReviewStep::Idle => panic!("the resumed job is taken again"),
        }
    };
    assert_eq!(finished.state.as_str(), "succeeded");
    assert_eq!(
        (finished.completed_count, finished.succeeded_count),
        (30, 30)
    );
    assert_eq!(
        states(),
        vec![("pending".to_owned(), 2), ("rejected".to_owned(), 30)],
        "only the chosen reason's reviews are kept as tagged"
    );

    // A retry of one sub-folder rule picks only the albums inside it.
    let (status, mut settings) = app
        .call("GET", "/api/v3/settings/library", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    let revision = settings["policy_revision"].clone();
    settings["library_roots"][0]["rules"] = json!([
        {"id": "inside-rule", "relative_path": "inside", "policy": "automatic"}
    ]);
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/library",
            &headers,
            Some(json!({"settings": settings, "expected_policy_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    file("retry-inside".to_owned(), inside.clone()).await;
    file("retry-outside".to_owned(), outside.clone()).await;
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/retry-pending",
            &headers,
            Some(json!({"scope_ids": ["inside-rule"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["started"], json!(1));
    let retry_job = body["job"]["id"].as_str().expect("job id").to_owned();
    let albums: Vec<String> = db
        .prepare("SELECT local_album_id FROM library_operation_work WHERE job_id = ?1")
        .expect("prepare")
        .query_map([&retry_job], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(albums, vec![inside.clone()]);
    let per_album: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_operation_jobs \
             WHERE kind = 'explicit_reidentification'",
            [],
            |row| row.get(0),
        )
        .expect("jobs read");
    assert_eq!(per_album, 0, "no job per album");
    while !matches!(step().await, ReviewStep::Ended(_)) {}
    let state_of = |id: &str| -> String {
        db.query_row(
            "SELECT state FROM library_identify_reviews WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .expect("review reads")
    };
    assert_eq!(state_of("retry-inside"), "dismissed");
    assert_eq!(state_of("retry-outside"), "pending");
    rig.stop().await;
}

/// A review job whose step fails to record a review's outcome puts that
/// review back to pending and does it on a later step, so the job never
/// ends with a review it skipped over.
#[tokio::test]
async fn a_review_job_step_that_fails_to_record_does_the_review_again() {
    use droppedneedle_library::reviews::service::ReviewStep;

    let rig = Rig::start("lib-review-job-retake").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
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
    app.state()
        .jobs
        .supervisor()
        .cancel(
            droppedneedle_library::jobs::worker::JOB_NAME,
            std::time::Duration::from_secs(5),
        )
        .await;
    let ops = app.state().library_services.operations.clone();
    let step = || {
        let ops = ops.clone();
        async move {
            tokio::task::spawn_blocking(move || ops.run_review_step("journey"))
                .await
                .expect("step joins")
        }
    };
    let db = app.db();
    for n in 0..3 {
        app.seed_with(
            "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
             candidates_json, state, created_at, updated_at) \
             VALUES (?1, ?2, 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1)",
            [format!("keep-{n}"), album.clone()],
        )
        .await;
    }
    let selection = json!({"action": "keep_tagged", "filter": {}});
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-apply",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job_id = body["job"]["id"].as_str().expect("job id").to_owned();

    // Recording the second review's outcome fails once.
    app.seed(
        "CREATE TRIGGER fail_second_outcome BEFORE UPDATE OF state ON library_operation_work \
         WHEN NEW.ordinal = 1 AND NEW.state = 'succeeded' \
         BEGIN SELECT RAISE(ABORT, 'outcome write failed'); END;",
    )
    .await;
    assert!(matches!(step().await, Ok(ReviewStep::Worked(_))));
    assert!(step().await.is_err(), "the outcome write fails");
    let state_of = |ordinal: i64| -> String {
        db.query_row(
            "SELECT state FROM library_operation_work WHERE job_id = ?1 AND ordinal = ?2",
            rusqlite::params![job_id, ordinal],
            |row| row.get(0),
        )
        .expect("work reads")
    };
    assert_eq!(state_of(1), "pending", "the review goes back to pending");
    app.seed("DROP TRIGGER fail_second_outcome").await;

    let finished = loop {
        match step().await.expect("step runs") {
            ReviewStep::Worked(_) => {}
            ReviewStep::Ended(job) => break job,
            ReviewStep::Idle => panic!("the released job is taken again"),
        }
    };
    assert_eq!(finished.state.as_str(), "succeeded");
    assert_eq!((finished.completed_count, finished.succeeded_count), (3, 3));
    let rejected: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_reviews WHERE state = 'rejected'",
            [],
            |row| row.get(0),
        )
        .expect("reviews read");
    assert_eq!(rejected, 3);
    rig.stop().await;
}

/// A review job a stopped process held part way through goes back to the
/// queue at start, with the review it was on pending again, and the next
/// worker finishes every review.
#[tokio::test]
async fn a_review_job_left_running_by_a_restart_finishes_its_reviews() {
    use droppedneedle_library::reviews::service::ReviewStep;

    let rig = Rig::start("lib-review-job-recovery").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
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
    app.state()
        .jobs
        .supervisor()
        .cancel(
            droppedneedle_library::jobs::worker::JOB_NAME,
            std::time::Duration::from_secs(5),
        )
        .await;
    let ops = app.state().library_services.operations.clone();
    let step = |owner: &'static str| {
        let ops = ops.clone();
        async move {
            tokio::task::spawn_blocking(move || ops.run_review_step(owner))
                .await
                .expect("step joins")
                .expect("step runs")
        }
    };
    let db = app.db();
    for n in 0..3 {
        app.seed_with(
            "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
             candidates_json, state, created_at, updated_at) \
             VALUES (?1, ?2, 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1)",
            [format!("keep-{n}"), album.clone()],
        )
        .await;
    }
    let selection = json!({"action": "keep_tagged", "filter": {}});
    let (status, preview) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/bulk-apply",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job_id = body["job"]["id"].as_str().expect("job id").to_owned();

    // The old process settled one review and was taking the next when it
    // stopped, its lease still current.
    assert!(matches!(step("stopped").await, ReviewStep::Worked(_)));
    app.seed_with(
        "UPDATE library_operation_work SET state = 'running' \
         WHERE job_id = ?1 AND ordinal = 1",
        [&job_id],
    )
    .await;
    let work_state = |ordinal: i64| -> String {
        db.query_row(
            "SELECT state FROM library_operation_work WHERE job_id = ?1 AND ordinal = ?2",
            rusqlite::params![job_id, ordinal],
            |row| row.get(0),
        )
        .expect("work reads")
    };
    let job_state = || -> String {
        db.query_row(
            "SELECT state FROM library_operation_jobs WHERE id = ?1",
            [&job_id],
            |row| row.get(0),
        )
        .expect("job reads")
    };
    assert!(
        matches!(step("started").await, ReviewStep::Idle),
        "a held job is not taken while its lease runs"
    );

    let recover = ops.clone();
    tokio::task::spawn_blocking(move || recover.recover_at_start())
        .await
        .expect("recovery joins")
        .expect("recovery runs");
    assert_eq!(job_state(), "queued");
    assert_eq!(work_state(0), "succeeded");
    assert_eq!(work_state(1), "pending", "the review it was on is pending");

    let finished = loop {
        match step("started").await {
            ReviewStep::Worked(_) => {}
            ReviewStep::Ended(job) => break job,
            ReviewStep::Idle => panic!("the recovered job is taken again"),
        }
    };
    assert_eq!(finished.state.as_str(), "succeeded");
    assert_eq!((finished.completed_count, finished.succeeded_count), (3, 3));
    let rejected: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_reviews WHERE state = 'rejected'",
            [],
            |row| row.get(0),
        )
        .expect("reviews read");
    assert_eq!(rejected, 3);
    rig.stop().await;
}

/// Two people read the same review. Once one has acted on it, every
/// action the other sends with the revision they read is refused as
/// stale, and the review stays as the first person left it.
#[tokio::test]
async fn a_review_action_on_a_stale_revision_is_refused() {
    let rig = Rig::start("lib-review-stale").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let admin = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "album-s/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "album-s/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    app.seed_with(
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
             candidates_json, state, created_at, updated_at) \
             VALUES ('rev-s', ?1, 'WEAK_MATCH', '[]', 'pending', 1, 1)",
        [&album],
    )
    .await;
    let curator = app.login_user("cora").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", curator.user_id),
            &admin,
            Some(json!({"role": "trusted"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let curator = [("authorization", curator.authorization.as_str())];

    // Both read the review at its first revision.
    let (status, read) = app
        .call("GET", "/api/v3/library/reviews/rev-s", &admin, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let seen = read["row_revision"].clone();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/reviews/rev-s/dismiss",
            &curator,
            Some(json!({"expected_revision": seen})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (action, body) in [
        ("keep-tagged", json!({"expected_revision": seen})),
        ("dismiss", json!({"expected_revision": seen})),
        ("detach", json!({"expected_revision": seen})),
        ("exclude", json!({"expected_revision": seen})),
        ("restore", json!({"expected_revision": seen})),
        ("retry", json!({"expected_revision": seen})),
        (
            "approve",
            json!({"candidate_key": "rg:rel", "expected_revision": seen}),
        ),
    ] {
        let (status, answer) = app
            .call(
                "POST",
                &format!("/api/v3/library/reviews/rev-s/{action}"),
                &admin,
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {answer}");
        assert_eq!(
            answer["error"]["code"],
            json!("STALE_REVISION"),
            "{action}: {answer}"
        );
    }
    let (_, after) = app
        .call("GET", "/api/v3/library/reviews/rev-s", &admin, None)
        .await;
    assert_eq!(after["state"], json!("dismissed"));
    rig.stop().await;
}

/// A Library Management preview a person starts does not plan an album
/// whose chosen edition is still being placed: each of its files is blocked
/// with EDITION_REMAP_PENDING, and the other album of the preview plans.
#[tokio::test]
async fn management_preview_blocks_an_album_whose_edition_is_being_placed() {
    use droppedneedle_library::management::models::{ItemFilter, Selection, SelectionKind};
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("lib-remap-management", |_| {}).await;
    let (waiting, _) = managed.add_album("waiting", 2).await;
    let (other, _) = managed.add_album("other", 2).await;
    managed
        .db()
        .execute(
            "INSERT INTO library_edition_remap_queue \
             (local_album_id, release_mbid, queued_at, attempts, not_before_at, origin) \
             VALUES (?1, ?2, 0, 0, 1e15, 'album_pin')",
            rusqlite::params![waiting, REL_1],
        )
        .expect("remap row queued");
    let management = managed.management();
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![waiting.clone(), other.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("preview-remap".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview queued");
    assert!(management_step(&managed.library).await, "planning runs");
    let page = management
        .items(&handle.job_id, -1, 100, &ItemFilter::default())
        .expect("items page");
    assert_eq!(page.items.len(), 4, "two files of each album");
    for item in &page.items {
        let reason = item.facts.reason.as_ref();
        if item.album_id == waiting {
            let reason = reason.expect("the waiting album has a reason");
            assert_eq!(reason.code, "EDITION_REMAP_PENDING");
            assert_eq!(
                reason.message,
                "Still matching this album to the edition you chose."
            );
            assert_eq!(reason.action, "Try again in a moment.");
        } else {
            assert_eq!(reason, None, "the other album plans as before");
        }
    }
}

/// Automatic management is not held back by a queued edition: the run
/// goes ahead and no file carries EDITION_REMAP_PENDING.
#[tokio::test]
async fn automatic_run_is_not_held_by_an_edition_being_placed() {
    use droppedneedle_library::management::models::ItemFilter;

    let managed = ManagedLibrary::start("lib-remap-automatic", |_| {}).await;
    let (album, _) = managed.add_album("automatic", 2).await;
    managed
        .db()
        .execute(
            "INSERT INTO library_edition_remap_queue \
             (local_album_id, release_mbid, queued_at, attempts, not_before_at, origin) \
             VALUES (?1, ?2, 0, 0, 1e15, 'album_pin')",
            rusqlite::params![album, REL_1],
        )
        .expect("remap row queued");
    managed.activate().await;
    managed.look(&album).await;
    let last = managed.automatic_runs().pop().expect("a run");
    assert_eq!(last.0, "succeeded");
    let management = managed.management();
    let (history, _) = management.history(Default::default()).expect("history");
    let run = history
        .iter()
        .find(|item| item.origin == "scan_discovered")
        .expect("an automatic run");
    let page = management
        .items(&run.job.id, -1, 100, &ItemFilter::default())
        .expect("items page");
    assert!(!page.items.is_empty(), "the run planned the album");
    assert!(page.items.iter().all(|item| {
        item.facts
            .reason
            .as_ref()
            .is_none_or(|reason| reason.code != "EDITION_REMAP_PENDING")
    }));
}

/// A merge into an album whose edition someone chose (by hand, or carried
/// from v2) puts the merged files on that edition in the background and
/// changes nothing else: who chose it and when, the identity's revision,
/// "leave unmanaged", the taken-over mark and the scan's stamp stay. A file
/// already on the edition keeps its row; a merged-in second copy of it
/// stays unplaced rather than take its release track.
#[tokio::test]
async fn a_merge_places_files_on_the_edition_the_album_has() {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    for source in ["manual", "legacy_import"] {
        let rig = Rig::start(&format!("lib-merge-place-{source}")).await;
        let app = &rig.app;
        let auth = app.login_admin().await;
        let headers = [("authorization", auth.as_str())];
        let music = app.config.root_app_dir.join("music");
        plant(&music, "a/01.flac", "flac_full_01.flac");
        plant(&music, "a/02.flac", "flac_full_02.flac");
        plant(&music, "b/01.flac", "flac_full_01.flac");
        let third = plant(&music, "b/03.flac", "flac_full_02.flac");
        save_tags(
            &third,
            &[
                TagEdit::verbatim(TagField::Title, vec!["Three".to_owned()]),
                TagEdit::verbatim(TagField::TrackNumber, vec!["3".to_owned()]),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            ],
        )
        .expect("third track tagged");
        rig.identify.recall_from(one_track_per_title);
        rig.hold_identification().await;
        app.add_library_folder("music", &music).await;
        app.scan_library().await;
        let store = &rig.scan_store;
        let track = |rel: &str| {
            store
                .track_at("music", rel)
                .unwrap()
                .expect("track indexed")
        };
        let (a1, a2, b1, b3) = (
            track("a/01.flac"),
            track("a/02.flac"),
            track("b/01.flac"),
            track("b/03.flac"),
        );
        let album_a = store.album_for_track(&a1).unwrap().expect("album a");
        let album_b = store.album_for_track(&b1).unwrap().expect("album b");
        assert_ne!(album_a, album_b, "{source}");
        assert_eq!(
            store.album_for_track(&b3).unwrap().as_deref(),
            Some(album_b.as_str())
        );

        let db = app.db();
        app.seed(&format!(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('curator', 'Curator', 'admin', 0); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
             selected_at, row_revision) VALUES ('{album_a}', 'musicbrainz', 'rg-1', '{REL_1}', \
             '{source}', 'curator', 1234500, 7); \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source, selected_at) VALUES \
             ('{a1}', 'musicbrainz', 'rec-a1', '{REL_1}', 'rt-1', 1, 1, 'manual', 1), \
             ('{a2}', 'musicbrainz', 'rec-a2', '{REL_1}', 'rt-2', 1, 2, 'manual', 1), \
             ('{b1}', 'musicbrainz', 'rec-b1', '{REL_2}', 'other-1', 1, 1, 'automatic', 1), \
             ('{b3}', 'musicbrainz', 'rec-b3', '{REL_2}', 'other-3', 1, 3, 'automatic', 1); \
             INSERT INTO library_management_exclusions (local_album_id, reason, \
             excluded_by_user_id, excluded_at) VALUES ('{album_a}', 'leave_unmanaged', \
             'curator', 1); \
             INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
             VALUES ('{album_a}', 'files_changed', 1234); \
             INSERT INTO library_management_automatic_queue (local_album_id, queued_at, \
             not_before_at, retag_followed_at) VALUES ('{album_a}', 1, 1, 5678);"
        ))
        .await;
        let chosen = choice_row(&db, &album_a);
        let held = [placement(&db, &a1), placement(&db, &a2)];

        let selection = json!({"track_ids": [b1, b3], "target_album_id": album_a});
        let (status, preview) = app
            .call(
                "POST",
                "/api/v3/library/albums/merge-preview",
                &headers,
                Some(selection.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert!(
            preview["edition_changes"]
                .as_array()
                .expect("edition changes")
                .iter()
                .any(|change| change["change"] == json!("remap_queued")),
            "{source}: the preview says the files will be placed: {preview}"
        );
        let mut apply = selection;
        apply["preview_token"] = preview["preview_token"].clone();
        let (status, body) = app
            .call(
                "POST",
                "/api/v3/library/albums/merge",
                &headers,
                Some(apply),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        rig.edition_settled(&album_a).await;

        let (release, release_track, _) = placement(&db, &b3);
        assert_eq!(
            (release.as_deref(), release_track.as_deref()),
            (Some(REL_1), Some("rt-3")),
            "{source}: the merged file is on the edition"
        );
        assert_eq!(
            [placement(&db, &a1), placement(&db, &a2)],
            held,
            "{source}: the files already on it keep their rows"
        );
        assert_eq!(
            placement(&db, &b1).0,
            None,
            "{source}: a second copy stays unplaced"
        );
        assert_eq!(choice_row(&db, &album_a), chosen, "{source}");
        let kept: (i64, i64, Option<i64>) = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM library_management_exclusions \
                 WHERE local_album_id = ?1), \
                 (SELECT COUNT(*) FROM library_album_takeovers WHERE local_album_id = ?1), \
                 (SELECT retag_followed_at FROM library_management_automatic_queue \
                 WHERE local_album_id = ?1)",
                [&album_a],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("album a reads");
        assert_eq!(
            kept,
            (1, 1, Some(5678)),
            "{source}: leave unmanaged, the mark and the stamp stay"
        );
        rig.stop().await;
    }
}

/// A file that joins the album while MusicBrainz is being asked was not
/// weighed by the answer: it keeps its row and is placed on the next try,
/// never cleared as a file the edition has no track for.
#[tokio::test]
async fn a_file_that_joins_while_musicbrainz_is_asked_is_placed_next() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let rig = Rig::start("lib-place-late-file").await;
    let app = &rig.app;
    let music = app.config.root_app_dir.join("music");
    plant(&music, "a/01.flac", "flac_full_01.flac");
    plant(&music, "a/02.flac", "flac_full_02.flac");
    let third = plant(&music, "b/03.flac", "flac_full_02.flac");
    save_tags(
        &third,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Three".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["3".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("third track tagged");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    app.scan_library().await;
    let store = &rig.scan_store;
    let track = |rel: &str| {
        store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed")
    };
    let (a1, a2, b3) = (track("a/01.flac"), track("a/02.flac"), track("b/03.flac"));
    let album = store.album_for_track(&a1).unwrap().expect("album");
    let db = app.db();
    app.seed(&format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator', 'Curator', 'admin', 0); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
         selected_at, row_revision) VALUES ('{album}', 'musicbrainz', 'rg-1', '{REL_1}', \
         'manual', 'curator', 1234500, 7); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, medium_position, \
         release_track_position, decision_source, selected_at) VALUES \
         ('{a1}', 'musicbrainz', 'rec-a1', '{REL_1}', 'rt-1', 1, 1, 'manual', 1), \
         ('{a2}', 'musicbrainz', 'rec-a2', '{REL_1}', 'rt-2', 1, 2, 'manual', 1), \
         ('{b3}', 'musicbrainz', 'rec-b3', '{REL_2}', 'other-3', 1, 3, 'automatic', 1);"
    ))
    .await;
    let held = [placement(&db, &a1), placement(&db, &a2)];
    // The first answer is made from the album as it was asked about; the
    // third file joins the album while that answer is on its way.
    let joined = Arc::new(AtomicBool::new(false));
    let db_path = app.config.library_db_path.clone();
    let (late, target) = (b3.clone(), album.clone());
    rig.identify.recall_from(move |facts| {
        if !joined.swap(true, Ordering::SeqCst) {
            droppedneedle_kernel::db::open_connection(&db_path)
                .expect("db opens")
                .execute(
                    "UPDATE local_tracks SET local_album_id = ?1 WHERE id = ?2",
                    [&target, &late],
                )
                .expect("the file joins the album");
        }
        one_track_per_title(facts)
    });
    app.seed_with(
        "INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, queued_at, \
         origin) VALUES (?1, ?2, 1, 'place_only')",
        rusqlite::params![album, REL_1],
    )
    .await;
    rig.edition_settled(&album).await;

    let (release, release_track, _) = placement(&db, &b3);
    assert_eq!(
        (release.as_deref(), release_track.as_deref()),
        (Some(REL_1), Some("rt-3")),
        "the file that joined late is placed"
    );
    assert_eq!([placement(&db, &a1), placement(&db, &a2)], held);
    rig.stop().await;
}

/// A two-track album scanned into a library with no app around it, and a
/// `curator` who chose its edition. Returns the scratch folder, the
/// library, the album and its tracks.
async fn chosen_album_at_rest(tag: &str) -> (Scratch, LibrarySetup, String, Vec<String>) {
    let (scratch, library, music) = bare_library(tag).await;
    plant(&music, "album/01.flac", "flac_full_01.flac");
    plant(&music, "album/02.flac", "flac_full_02.flac");
    add_music_root(&library, &music).await;
    let tracks: Vec<String> = ["album/01.flac", "album/02.flac"]
        .iter()
        .map(|rel| {
            library
                .scan_store
                .track_at("music", rel)
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album = library
        .scan_store
        .album_for_track(&tracks[0])
        .unwrap()
        .expect("album");
    library
        .scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('curator', 'Curator', 'admin', 0); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
             selected_at, row_revision) VALUES ('{album}', 'musicbrainz', 'rg-1', '{REL_1}', \
             'manual', 'curator', 1234500, 7);"
        ))
        .expect("edition chosen");
    (scratch, library, album, tracks)
}

/// A release MusicBrainz lists under `REL_1` that none of the files fit.
fn unrelated_release(library: &LibrarySetup, album: &str) -> RecallResult {
    let mut recall = fitting_release(library, album);
    for (index, track) in recall.releases[0].tracks.iter_mut().enumerate() {
        track.title = format!("Nothing alike {index}");
        track.recording_id = format!("rec-elsewhere-{index}");
        track.position += 20;
        track.length_ms = Some(3_600_000);
    }
    recall
}

/// Files queued to be placed on a person's edition are placed only as the
/// album now stands. The edition is never given up: MusicBrainz not listing
/// it, listing it with tracks no file fits, or giving an answer that does
/// not read keeps the person's match; not answering waits. A match made
/// automatic since, or a later "leave unmanaged", drops the row unrun; a
/// "leave unmanaged" carried by a merge is kept as the files are placed;
/// a release listed under a newer id places them on the album's release.
#[tokio::test]
async fn a_queued_placement_runs_as_the_album_now_stands() {
    let exclusions = |db: &rusqlite::Connection, album: &str| -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM library_management_exclusions WHERE local_album_id = ?1",
            [album],
            |row| row.get::<_, i64>(0),
        )
        .expect("exclusion reads")
    };

    let case = "not listed";
    let (scratch, library, album, _) = chosen_album_at_rest("lib-place-not-listed").await;
    let mut db = scratch_db(&scratch);
    let chosen = choice_row(&db, &album);
    for _ in 0..2 {
        let tx = db.transaction().expect("transaction opens");
        assert!(
            droppedneedle_library::edition::choice::queue_placement(&tx, &album, 1.0)
                .expect("files queued"),
            "{case}"
        );
        tx.commit().expect("queued for good");
    }
    assert_eq!(
        remap_row(&db, &album),
        Some(("place_only".to_owned(), 0)),
        "{case}: queued twice is one row, still place_only"
    );
    remap_once(&library, &scratch.identify, RecallResult::default()).await;
    assert_eq!(remap_row(&db, &album), None, "{case}");
    assert_eq!(
        choice_row(&db, &album),
        chosen,
        "{case}: the person's match stays"
    );
    assert_eq!(
        match_state(&db, &album).as_deref(),
        Some("CHOSEN_EDITION_NOT_LISTED"),
        "{case}"
    );

    let case = "fits no file";
    let (scratch, library, album, _) = chosen_album_at_rest("lib-place-fits-nothing").await;
    let db = scratch_db(&scratch);
    let chosen = choice_row(&db, &album);
    queue_remap_row(&library, &album, "place_only");
    let recall = unrelated_release(&library, &album);
    remap_once(&library, &scratch.identify, recall).await;
    assert_eq!(remap_row(&db, &album), None, "{case}");
    assert_eq!(
        choice_row(&db, &album),
        chosen,
        "{case}: the person's match stays"
    );
    assert_eq!(
        match_state(&db, &album).as_deref(),
        Some("CHOSEN_EDITION_FITS_NO_FILE"),
        "{case}"
    );

    let case = "not answering";
    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-place-unavailable").await;
    let db = scratch_db(&scratch);
    queue_remap_row(&library, &album, "place_only");
    remap_once(
        &library,
        &scratch.identify,
        RecallResult {
            provider_deferred: true,
            ..RecallResult::default()
        },
    )
    .await;
    assert_eq!(
        remap_row(&db, &album),
        Some(("place_only".to_owned(), 1)),
        "{case}"
    );
    assert_eq!(match_state(&db, &album), None, "{case}");
    assert!(
        tracks.iter().all(|track| placement(&db, track).0.is_none()),
        "{case}: nothing placed while MusicBrainz is away"
    );

    let case = "answer does not read";
    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-pin-unreadable").await;
    let db = scratch_db(&scratch);
    let chosen = choice_row(&db, &album);
    queue_remap_row(&library, &album, "album_pin");
    remap_once(
        &library,
        &scratch.identify,
        RecallResult {
            failure_code: Some(
                droppedneedle_library::identify::providers::RELEASE_UNREADABLE.to_owned(),
            ),
            ..RecallResult::default()
        },
    )
    .await;
    assert_eq!(
        remap_row(&db, &album),
        Some(("album_pin".to_owned(), 1)),
        "{case}"
    );
    assert_eq!(
        choice_row(&db, &album),
        chosen,
        "{case}: the person's match stays"
    );
    assert_eq!(match_state(&db, &album), None, "{case}");
    assert!(
        tracks.iter().all(|track| placement(&db, track).0.is_none()),
        "{case}: nothing placed"
    );

    let case = "made automatic since";
    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-place-made-automatic").await;
    let db = scratch_db(&scratch);
    queue_remap_row(&library, &album, "place_only");
    db.execute(
        "UPDATE local_album_external_identities SET decision_source = 'automatic', \
         selected_by_user_id = NULL WHERE local_album_id = ?1",
        [&album],
    )
    .expect("made automatic");
    let recall = fitting_release(&library, &album);
    remap_once(&library, &scratch.identify, recall).await;
    assert_eq!(remap_row(&db, &album), None, "{case}");
    assert!(
        tracks.iter().all(|track| placement(&db, track).0.is_none()),
        "{case}"
    );

    let case = "left unmanaged since";
    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-place-left-unmanaged").await;
    let db = scratch_db(&scratch);
    queue_remap_row(&library, &album, "album_pin");
    db.execute_batch(&format!(
        "UPDATE local_album_external_identities SET release_mbid = NULL, \
         row_revision = row_revision + 1 WHERE local_album_id = '{album}'; \
         INSERT INTO library_management_exclusions (local_album_id, reason, \
         excluded_by_user_id, excluded_at) VALUES ('{album}', 'leave_unmanaged', \
         'curator', 1);"
    ))
    .expect("left unmanaged");
    let left = choice_row(&db, &album);
    let recall = fitting_release(&library, &album);
    remap_once(&library, &scratch.identify, recall).await;
    assert_eq!(remap_row(&db, &album), None, "{case}");
    assert_eq!(
        choice_row(&db, &album),
        left,
        "{case}: the old release is not sealed back"
    );
    assert_eq!(exclusions(&db, &album), 1, "{case}");
    assert!(
        tracks.iter().all(|track| placement(&db, track).0.is_none()),
        "{case}"
    );

    let case = "carried leave unmanaged";
    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-place-keeps-hold").await;
    let db = scratch_db(&scratch);
    queue_remap_row(&library, &album, "album_pin");
    db.execute(
        "INSERT INTO library_management_exclusions (local_album_id, reason, \
         excluded_by_user_id, excluded_at) VALUES (?1, 'leave_unmanaged', 'curator', 1)",
        [&album],
    )
    .expect("left unmanaged");
    let recall = fitting_release(&library, &album);
    remap_once(&library, &scratch.identify, recall).await;
    assert_eq!(remap_row(&db, &album), None, "{case}");
    assert!(
        tracks
            .iter()
            .all(|track| placement(&db, track).0.as_deref() == Some(REL_1)),
        "{case}"
    );
    assert_eq!(exclusions(&db, &album), 1, "{case}");

    let case = "listed under a merged id";
    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-place-merged").await;
    let db = scratch_db(&scratch);
    queue_remap_row(&library, &album, "album_pin");
    let mut recall = fitting_release(&library, &album);
    recall.releases[0].id = REL_2.to_owned();
    recall.releases[0].old_ids = vec![REL_1.to_owned()];

    remap_once(&library, &scratch.identify, recall).await;
    assert_eq!(remap_row(&db, &album), None, "{case}");
    for track in &tracks {
        assert_eq!(
            placement(&db, track).0.as_deref(),
            Some(REL_1),
            "{case}: on the album's release"
        );
    }
}

/// A curator approving a release, with the evidence for each file, makes
/// it their choice and queues the files to be placed on it, replacing what
/// was queued (here a release-group pin's row). The approval itself leaves
/// the files' rows alone. Placing the files then puts each on its release
/// track with its position and changes nothing of the album's match, so
/// the approval's undo still puts the album back as it was.
#[tokio::test]
async fn an_approved_release_is_placed_and_its_undo_survives() {
    use droppedneedle_library::identify::models::{
        CandidateEvidence, EvidenceClass, TrackEvidence,
    };

    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-place-approved").await;
    let db = scratch_db(&scratch);
    queue_remap_row(&library, &album, "group_pin");
    let chosen = choice_row(&db, &album);
    let files: Vec<_> = tracks.iter().map(|track| placement(&db, track)).collect();
    let mut recall = fitting_release(&library, &album);
    recall.releases[0].id = REL_2.to_owned();
    recall.releases[0].release_group_id = "rg-2".to_owned();
    let release = recall.releases[0].clone();
    droppedneedle_library::test_support::file_review(
        &library.identify_store,
        "rev-approved",
        &album,
        "EDITION_UNCERTAIN",
        vec![CandidateEvidence {
            candidate_key: format!("rg-2:{REL_2}"),
            release_group_mbid: "rg-2".to_owned(),
            release_mbid: Some(REL_2.to_owned()),
            album_title: "Album".to_owned(),
            album_artist_name: String::new(),
            track_evidence: tracks
                .iter()
                .zip(&release.tracks)
                .map(|(track, on_release)| TrackEvidence {
                    local_track_id: track.clone(),
                    classification: EvidenceClass::Supported,
                    evidence_kinds: Vec::new(),
                    recording_mbid: Some(on_release.recording_id.clone()),
                    release_track_mbid: Some(on_release.id.clone()),
                    diff: None,
                })
                .collect(),
            score: 1.0,
            reason_code: "EDITION_UNCERTAIN".to_owned(),
            distance: 0.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        }],
    )
    .unwrap();

    approve(&library, "rev-approved", &format!("rg-2:{REL_2}"));
    assert_eq!(remap_row(&db, &album), Some(("album_pin".to_owned(), 0)));
    let after: Vec<_> = tracks.iter().map(|track| placement(&db, track)).collect();
    assert_eq!(after, files, "the approval leaves the files");

    remap_once(&library, &scratch.identify, recall).await;
    assert_eq!(remap_row(&db, &album), None);
    for (track, on_release) in tracks.iter().zip(&release.tracks) {
        let placed: (
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<i64>,
            String,
        ) = db
            .query_row(
                "SELECT release_mbid, release_track_mbid, medium_position, \
                 release_track_position, decision_source \
                 FROM local_track_external_identities WHERE local_track_id = ?1",
                [track],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("placed");
        assert_eq!(
            placed,
            (
                Some(REL_2.to_owned()),
                Some(on_release.id.clone()),
                Some(i64::from(on_release.disc)),
                Some(i64::from(on_release.position)),
                "manual".to_owned()
            )
        );
    }

    crate::common::library::operations(&library)
        .undo_edition_choice(&album, shown_revision(&library, &album), "curator", None)
        .expect("the approval's undo still applies");
    let undone = choice_row(&db, &album);
    assert_eq!(
        (&undone.0, &undone.1, &undone.2, undone.3),
        (&chosen.0, &chosen.1, &chosen.2, chosen.3),
        "the album is as before the approval"
    );
    let files_now: Vec<_> = tracks.iter().map(|track| placement(&db, track)).collect();
    assert_eq!(
        files_now
            .iter()
            .map(|row| (&row.0, &row.1))
            .collect::<Vec<_>>(),
        files.iter().map(|row| (&row.0, &row.1)).collect::<Vec<_>>(),
        "the files are as before"
    );
}

/// A release a curator approved that MusicBrainz then does not list stays
/// the curator's choice, and the album says why its files are not on it.
#[tokio::test]
async fn an_approved_release_that_is_not_listed_stays_chosen() {
    use droppedneedle_library::identify::models::{
        CandidateEvidence, EvidenceClass, TrackEvidence,
    };

    let (scratch, library, album, tracks) = chosen_album_at_rest("lib-approved-not-listed").await;
    let db = scratch_db(&scratch);
    let release = fitting_release(&library, &album).releases[0].clone();
    droppedneedle_library::test_support::file_review(
        &library.identify_store,
        "rev-not-listed",
        &album,
        "EDITION_UNCERTAIN",
        vec![CandidateEvidence {
            candidate_key: format!("rg-2:{REL_2}"),
            release_group_mbid: "rg-2".to_owned(),
            release_mbid: Some(REL_2.to_owned()),
            album_title: "Album".to_owned(),
            album_artist_name: String::new(),
            track_evidence: tracks
                .iter()
                .zip(&release.tracks)
                .map(|(track, on_release)| TrackEvidence {
                    local_track_id: track.clone(),
                    classification: EvidenceClass::Supported,
                    evidence_kinds: Vec::new(),
                    recording_mbid: Some(on_release.recording_id.clone()),
                    release_track_mbid: Some(on_release.id.clone()),
                    diff: None,
                })
                .collect(),
            score: 1.0,
            reason_code: "EDITION_UNCERTAIN".to_owned(),
            distance: 0.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        }],
    )
    .unwrap();
    approve(&library, "rev-not-listed", &format!("rg-2:{REL_2}"));
    let approved = choice_row(&db, &album);

    remap_once(&library, &scratch.identify, RecallResult::default()).await;
    assert_eq!(remap_row(&db, &album), None);
    assert_eq!(choice_row(&db, &album), approved, "the approval stands");
    assert_eq!(
        (approved.0.as_str(), approved.1.as_deref()),
        ("manual", Some(REL_2))
    );
    assert_eq!(
        match_state(&db, &album).as_deref(),
        Some("CHOSEN_EDITION_NOT_LISTED")
    );
    crate::common::library::operations(&library)
        .undo_edition_choice(&album, shown_revision(&library, &album), "curator", None)
        .expect("the approval's undo still applies");
}

/// An album retagged by hand across two scans, whose edition a person
/// chose and whose files the app never wrote, is joined with that edition.
/// Placing the files on it and the automatic look that follows write no
/// file and leave the match as it was; the album is left unmanaged.
#[tokio::test]
async fn a_joined_album_gets_its_files_placed_and_stays_the_users() {
    let managed = ManagedLibrary::start("lib-place-joined", |_| {}).await;
    managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 4).await;
    managed.activate().await;
    managed
        .db()
        .execute(
            "UPDATE local_track_external_identities SET release_mbid = 'rel-elsewhere' \
             WHERE local_track_id IN (?1, ?2)",
            [&tracks[0], &tracks[1]],
        )
        .expect("two files on another release");
    assert_eq!(
        managed.album_of(&tracks[0]),
        album,
        "one album before the retag"
    );
    let bytes = || -> Vec<String> {
        tracks
            .iter()
            .map(|track| file_sha256(&managed.path(track)))
            .collect()
    };

    managed.rename_outside(&tracks[..2], "Renamed").await;
    let new = managed.album_of(&tracks[0]);
    assert_ne!(new, album, "the first half sits on a row of its own");
    managed.rename_outside(&tracks[2..], "Renamed").await;
    assert_eq!(managed.album_of(&tracks[3]), new, "joined");
    let edited = bytes();
    let db = managed.db();
    let chosen = choice_row(&db, &new);
    assert_eq!(chosen.0, "manual");

    assert!(
        crate::common::library::operations(&managed.library)
            .remap_next()
            .await
            .expect("remap step"),
        "the files wait to be placed"
    );
    assert_eq!(remap_row(&db, &new), None);
    for track in &tracks {
        assert_eq!(
            placement(&db, track).0,
            chosen.1,
            "every file is on the edition"
        );
    }
    managed.worker_looks().await;
    assert_eq!(managed.mark(&new).as_deref(), Some("retag_followed"));
    assert_eq!(bytes(), edited, "nothing written");
    assert_eq!(choice_row(&db, &new), chosen, "the match is as it was");
}

/// A stale preview is nobody's work: an album retagged across two scans is
/// joined although the preview planned it, whether it is a dry run set
/// aside for another one (made before a rule was changed) or a preview
/// left ready past its expiry.
#[tokio::test]
async fn a_stale_preview_does_not_hold_a_join_back() {
    for case in ["set aside", "expired"] {
        let tag = if case == "set aside" {
            "lib-replaced-dry-run"
        } else {
            "lib-expired-preview"
        };
        let managed = ManagedLibrary::start(tag, |_| {}).await;
        managed.add_album("first", 1).await;
        let (album, tracks) = managed.add_album("second", 4).await;
        if case == "set aside" {
            managed
                .dry_run("set-aside", |settings| {
                    settings.preview_retention_hours = 48
                })
                .await;
        }
        managed.activate().await;
        let db = managed.db();
        if case == "expired" {
            let left_ready = db
                .execute(
                    "UPDATE library_operation_jobs SET state = 'ready', terminal_code = NULL, \
                     terminal_at = NULL WHERE id IN (SELECT job_id FROM \
                     library_management_job_snapshots \
                     WHERE proposed_settings_revision IS NOT NULL)",
                    [],
                )
                .expect("preview left ready");
            assert_eq!(left_ready, 1, "{case}: one preview");
            db.execute(
                "UPDATE library_management_job_snapshots SET phase = 'ready', \
                 preview_expires_at = 1, proposed_settings_revision = NULL \
                 WHERE proposed_settings_revision IS NOT NULL",
                [],
            )
            .expect("an ordinary preview, expired");
        }
        db.execute(
            "UPDATE local_track_external_identities SET release_mbid = 'rel-elsewhere' \
             WHERE local_track_id IN (?1, ?2)",
            [&tracks[0], &tracks[1]],
        )
        .expect("two files on another release");

        managed.rename_outside(&tracks[..2], "Renamed").await;
        let new = managed.album_of(&tracks[0]);
        assert_ne!(
            new, album,
            "{case}: the first half sits on a row of its own"
        );
        managed.rename_outside(&tracks[2..], "Renamed").await;
        assert_eq!(managed.album_of(&tracks[3]), new, "{case}");
        assert_eq!(
            choice_row(&db, &new).0,
            "manual",
            "{case}: joined with its match"
        );
    }
}
