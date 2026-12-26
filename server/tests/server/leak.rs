//! 5xx-leak brief: every server-fault path answers the fixed generic
//! envelope naming the request id, each closed-list answer its own fixed
//! sentence, each compat path its protocol's failure shape, and no leak
//! marker (path, host, secret) reaches the wire.

use crate::common::TestApp;

use axum::http::StatusCode;
use droppedneedle::handlers::test_hooks::LEAK_MARKERS;
use droppedneedle_kernel::{config::AppConfig, error::Unavailable};
use serde_json::json;

fn assert_fixed_envelope(text: &str, expected_id: &str) {
    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "error": {
                "code": "INTERNAL_ERROR",
                "message": "Internal server error",
                "details": {"error_id": expected_id},
            }
        })
    );
    for marker in LEAK_MARKERS {
        assert!(!text.contains(marker), "leaked {marker}");
    }
}

/// One app with the hooks: a typed fault, a raw 500 or 503 and a panic each
/// leave as the fixed envelope naming the request id (the caller's, or one
/// minted when it sent none), a 503 keeping its status and `Retry-After`.
#[tokio::test]
async fn every_native_5xx_leaves_as_the_fixed_envelope() {
    let app = TestApp::start_configured("leak", AppConfig::with_test_hooks).await;
    let rows: [(&str, Option<&str>, StatusCode, Option<&str>); 6] = [
        (
            "/__test__/typed-error",
            Some("leak-1"),
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
        (
            "/__test__/typed-error?status=503",
            Some("leak-1b"),
            StatusCode::SERVICE_UNAVAILABLE,
            Some("30"),
        ),
        (
            "/__test__/raw-500",
            Some("leak-3"),
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
        (
            "/__test__/raw-503",
            Some("leak-503"),
            StatusCode::SERVICE_UNAVAILABLE,
            Some("120"),
        ),
        (
            "/__test__/typed-error",
            None,
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
        (
            "/__test__/panic",
            Some("leak-2"),
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
    ];
    for (uri, sent_id, status, retry_after) in rows {
        let sent: Vec<(&str, &str)> = sent_id.map(|id| ("x-request-id", id)).into_iter().collect();
        let (got_status, headers, body) = app.raw("GET", uri, &sent, None).await;
        let text = String::from_utf8(body).unwrap();
        assert_eq!(got_status, status, "{uri} {sent_id:?}");
        let header_id = headers
            .get("x-request-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        match sent_id {
            Some(id) => assert_eq!(header_id, id, "{uri}"),
            None => assert!(
                uuid::Uuid::parse_str(&header_id).is_ok(),
                "{uri} minted {header_id}"
            ),
        }
        if let Some(wait) = retry_after {
            assert_eq!(headers.get("retry-after").unwrap(), wait, "{uri}");
        }
        assert_fixed_envelope(&text, &header_id);
    }
    app.stop().await;
}

/// One closed-list answer as the boundary must write it: code, status,
/// fixed sentence and the `Retry-After` the test variant carries.
type Golden = (&'static str, u16, &'static str, Option<&'static str>);

/// The closed list, written out by hand and never read from the kit. The
/// match has no wildcard, so a new variant fails to compile until its row
/// is written here.
fn golden(variant: &Unavailable) -> Golden {
    match variant {
        Unavailable::ServerBusy => (
            "SERVER_BUSY",
            503,
            "The server is busy. Try again in a moment.",
            Some("1"),
        ),
        Unavailable::MediaServer => (
            "REMOTE_UNAVAILABLE",
            502,
            "Your media server did not answer or returned an error.",
            None,
        ),
        Unavailable::UpstreamRefused => {
            ("UPSTREAM_REFUSED", 502, "GitHub refused the request", None)
        }
        Unavailable::UpstreamRateLimited { .. } => (
            "UPSTREAM_RATE_LIMITED",
            503,
            "GitHub is rate limiting this server, try again later",
            Some("42"),
        ),
        Unavailable::UpstreamError => ("UPSTREAM_ERROR", 502, "GitHub could not be reached", None),
        Unavailable::UpstreamUnreadable => (
            "UPSTREAM_UNREADABLE",
            502,
            "GitHub sent an answer DroppedNeedle could not read.",
            None,
        ),
        Unavailable::Provider { .. } => (
            "PROVIDER_UNAVAILABLE",
            503,
            "An outside service is not answering. Try again later.",
            Some("30"),
        ),
        Unavailable::UpgradeRequired => (
            "UPGRADE_REQUIRED",
            503,
            "DroppedNeedle needs its upgrade from v2. Open the web page to run it.",
            None,
        ),
        Unavailable::DiskFull => (
            "DISK_FULL",
            507,
            "The server's disk is full. An admin needs to free some space.",
            None,
        ),
        Unavailable::CardFeed => (
            "CARD_FEED_UNAVAILABLE",
            502,
            "The configured feed did not answer.",
            None,
        ),
    }
}

#[tokio::test]
async fn closed_list_answers_pass_the_boundary_with_their_sentence() {
    // One of each variant, beside the match above that gives its row.
    let variants = [
        Unavailable::ServerBusy,
        Unavailable::MediaServer,
        Unavailable::UpstreamRefused,
        Unavailable::UpstreamRateLimited {
            retry_after: Some(42),
        },
        Unavailable::UpstreamError,
        Unavailable::UpstreamUnreadable,
        Unavailable::Provider {
            provider: "listenbrainz",
            retry_after: Some(30),
        },
        Unavailable::UpgradeRequired,
        Unavailable::DiskFull,
        Unavailable::CardFeed,
    ];
    for variant in &variants {
        let answer = variant.answer();
        let (code, status, sentence, _) = golden(variant);
        assert_eq!(
            (answer.code, answer.status.as_u16(), answer.sentence),
            (code, status, sentence)
        );
    }

    let app = TestApp::start_configured("leak-unavailable", AppConfig::with_test_hooks).await;
    for variant in variants {
        let (code, status, sentence, retry_after) = golden(&variant);
        let request_id = format!("leak-{code}");
        let (got_status, headers, body) = app
            .raw(
                "GET",
                &format!("/__test__/unavailable/{code}"),
                &[("x-request-id", request_id.as_str())],
                None,
            )
            .await;
        assert_eq!(got_status.as_u16(), status, "{code}");
        assert_eq!(headers.get("x-request-id").unwrap(), request_id.as_str());
        assert_eq!(
            headers
                .get("retry-after")
                .map(|value| value.to_str().unwrap()),
            retry_after,
            "{code}"
        );
        let text = String::from_utf8(body).unwrap();
        let mut details = json!({"error_id": request_id});
        if code == "UPSTREAM_RATE_LIMITED" {
            details["retry_after"] = json!(42);
        }
        if code == "PROVIDER_UNAVAILABLE" {
            details["retry_after"] = json!(30);
            details["provider"] = json!("listenbrainz");
        }
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            json!({"error": {"code": code, "message": sentence, "details": details}}),
        );
        for marker in LEAK_MARKERS {
            assert!(!text.contains(marker), "{code} leaked {marker}");
        }
    }
    app.stop().await;
}

#[tokio::test]
async fn compat_5xx_answers_the_protocol_shape_with_status_and_retry_after() {
    let app = TestApp::start_configured("leak-compat", AppConfig::with_test_hooks).await;
    let cases = [
        ("/subsonic/rest/__test__/raw-503?f=json", "application/json"),
        ("/jellyfin/__test__/raw-503", ""),
    ];
    for (uri, content_type) in cases {
        let (status, headers, body) = app.raw("GET", uri, &[], None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert_eq!(headers.get("retry-after").unwrap(), "120", "{uri}");
        assert_eq!(
            headers.get("access-control-allow-origin").unwrap(),
            "*",
            "{uri}"
        );
        assert!(headers.get("x-request-id").is_some(), "{uri}");
        let text = String::from_utf8(body).unwrap();
        for marker in LEAK_MARKERS {
            assert!(!text.contains(marker), "{uri} leaked {marker}");
        }
        assert!(!text.contains("INTERNAL_ERROR"), "{uri}: {text}");
        if content_type.is_empty() {
            assert!(text.is_empty(), "{uri}: {text}");
            continue;
        }
        assert!(
            headers
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(content_type),
            "{uri}"
        );
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let reply = &json["subsonic-response"];
        assert_eq!(reply["status"], "failed", "{text}");
        assert_eq!(reply["error"]["code"], 0, "{text}");
        assert_eq!(reply["error"]["message"], "Internal server error", "{text}");
    }
    app.stop().await;
}

#[tokio::test]
async fn held_recheck_and_import_decision_never_leak_internal_errors() {
    let app = TestApp::start("leak-held-decision").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let admin_hdr = [("authorization", admin.as_str())];
    let ada_hdr = [("authorization", ada.authorization.as_str())];

    // Seed an open held entry for Ada with:
    // - a fingerprint_mismatch file (re-checkable)
    // - a library_folder_missing file carrying a host path in reason_detail
    let entry_id: i64 = app
        .seed_tx({
            let user_id = ada.user_id.clone();
            move |tx| {
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, artist_name, \
                     album_title, state, created_at, expires_at) \
                     VALUES (?1, 'download', 'album:rg-leak', 'Artist', 'Album', 'held', 1000, 9999999999999)",
                    [&user_id],
                )
                .unwrap();
                let entry_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     source, reason, reason_detail, state, created_at) \
                     VALUES (?1, 'held', 'missing.flac', '01.flac', 'soulseek', \
                     'fingerprint_mismatch', NULL, 'held', 1000)",
                    [entry_id],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     source, reason, reason_detail, state, created_at) \
                     VALUES (?1, 'held', 'path.flac', '02.flac', 'soulseek', \
                     'library_folder_missing', '/srv/secret/music-root', 'held', 1000)",
                    [entry_id],
                )
                .unwrap();
                entry_id
            }
        })
        .await;

    // GET /api/v3/held must scrub LibraryFolderMissing reason_detail.
    let (status, held_body) = app.call("GET", "/api/v3/held", &ada_hdr, None).await;
    assert_eq!(status, StatusCode::OK, "{held_body}");
    let held_text = held_body.to_string();
    assert!(
        !held_text.contains("/srv/secret/music-root"),
        "GET /api/v3/held leaked reason_detail: {held_text}"
    );
    let files = held_body["entries"][0]["files"].as_array().unwrap();
    let missing_file = files
        .iter()
        .find(|f| f["reason"] == "library_folder_missing")
        .unwrap();
    assert!(
        missing_file["reason_detail"].is_null(),
        "expected scrubbed reason_detail: {missing_file}"
    );

    // Force HeldService::claim() inside POST /api/v3/held/recheck to return HeldError::Unavailable.
    app.seed(
        "CREATE TRIGGER test_fail_held_claim BEFORE UPDATE ON acquire_held_entries \
         BEGIN SELECT RAISE(ABORT, 'sqlite disk I/O at /srv/secret/dn.db'); END;",
    )
    .await;
    let (status, bulk_body) = app
        .call(
            "POST",
            "/api/v3/held/recheck",
            &ada_hdr,
            Some(json!({ "entry_ids": [entry_id] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{bulk_body}");
    let bulk_text = bulk_body.to_string();
    for forbidden in [
        "sqlite",
        "/srv/secret",
        "held list unavailable",
        "held list busy",
    ] {
        assert!(
            !bulk_text.contains(forbidden),
            "POST /api/v3/held/recheck leaked {forbidden}: {bulk_text}"
        );
    }
    assert_eq!(
        bulk_body["results"][0]["message"], "The re-check failed.",
        "{bulk_body}"
    );
    app.seed("DROP TRIGGER test_fail_held_claim;").await;

    // Seed an import_folder held entry and break drop_import_jobs.staging_dir so
    // recheck_each -> on_disk -> import_folder_now fails with HeldError::Unavailable -> 409.
    let import_entry_id: i64 = app
        .seed_tx(move |tx| {
            tx.execute(
                "INSERT INTO drop_import_jobs (id, user_id, user_name, status, created_at, upload_name, staging_dir, source) \
                 VALUES ('job-1', NULL, '', 'completed', 1000, 'import', '/srv/secret/import', 'import_folder')",
                [],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO drop_import_items (id, job_id, folder_name, status, updated_at) \
                 VALUES (1, 'job-1', 'album', 'needs_review', 1000)",
                [],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO acquire_held_entries (user_id, origin, group_key, drop_item_id, \
                 artist_name, album_title, state, created_at, expires_at) \
                 VALUES (NULL, 'import_folder', 'drop:1', 1, 'Artist', 'Album', 'held', 1000, NULL)",
                [],
            )
            .unwrap();
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 source, reason, state, created_at) \
                 VALUES (?1, 'import', '01.flac', '01.flac', 'import_folder', \
                 'fingerprint_mismatch', 'held', 1000)",
                [id],
            )
            .unwrap();
            id
        })
        .await;
    app.seed("ALTER TABLE drop_import_jobs DROP COLUMN staging_dir;")
        .await;
    let (status, single_body) = app
        .call(
            "POST",
            &format!("/api/v3/held/{import_entry_id}/recheck"),
            &admin_hdr,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{single_body}");
    let single_text = single_body.to_string();
    for forbidden in [
        "staging_dir",
        "no such column",
        "held list unavailable",
        "held list busy",
    ] {
        assert!(
            !single_text.contains(forbidden),
            "POST /api/v3/held/{{id}}/recheck leaked {forbidden}: {single_text}"
        );
    }
    assert_eq!(
        single_body["error"]["message"], "The re-check failed.",
        "{single_body}"
    );

    // Seed non-admin tasks with internal ImportDecision details for LocalFault,
    // LibraryFolderMissing, and JournalUnreadable.
    app.seed_tx({
        let user_id = ada.user_id.clone();
        move |tx| {
            for (idx, (reason, detail)) in [
                ("local_fault", "io: /srv/secret/music permission denied"),
                ("library_folder_missing", "/srv/secret/music"),
                ("journal_unreadable", "database busy: acquire.land"),
            ]
            .into_iter()
            .enumerate()
            {
                let task_id = format!("t-leak-{idx}");
                tx.execute(
                    "INSERT INTO download_tasks (id, user_id, download_type, release_group_mbid, \
                     artist_name, album_title, status, progress_percent, downloaded_bytes, \
                     files_total, files_completed, files_failed, retry_count, created_at, updated_at) \
                     VALUES (?1, ?2, 'album', ?3, 'Artist', 'Album', 'failed', 0, 0, 1, 0, 1, 0, 1000, 1000)",
                    rusqlite::params![&task_id, &user_id, format!("rg-leak-{idx}")],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO download_import_decisions (task_id, outcome, reason_code, detail, \
                     files_total, files_imported, files_held, checks_json, missing_positions, decided_at) \
                     VALUES (?1, 'rejected', ?2, ?3, 1, 0, 0, '[]', '[]', 1000)",
                    rusqlite::params![&task_id, reason, detail],
                )
                .unwrap();
            }
        }
    })
    .await;

    let (status, tasks_body) = app
        .call("GET", "/api/v3/downloads/tasks", &ada_hdr, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{tasks_body}");
    let tasks_text = tasks_body.to_string();
    for forbidden in [
        "/srv/secret/music",
        "permission denied",
        "database busy",
        "acquire.land",
    ] {
        assert!(
            !tasks_text.contains(forbidden),
            "GET /api/v3/downloads/tasks leaked {forbidden}: {tasks_text}"
        );
    }
    let items = tasks_body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{tasks_body}");
    for item in items {
        assert_eq!(
            item["decision"]["detail"], "The server log has the details.",
            "{item}"
        );
    }

    app.stop().await;
}

#[tokio::test]
async fn publish_sandbox_and_plugin_and_valid_json_scrub_internals() {
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    use droppedneedle_plugins::install::{InstallError, unpack_zip};

    let app = TestApp::start("leak-sandbox-plugin-json").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let admin_hdr = [("authorization", admin.as_str())];
    let ada_hdr = [("authorization", ada.authorization.as_str())];

    // 1. Management sandbox_conflict and publish_error scrubbing (unit + HTTP boundary).
    use droppedneedle_library::management::{models::ManagementError, reasons};
    use droppedneedle_library::publish::{PublishError, session::publish_error};
    use droppedneedle_library::service::ServiceError;

    match reasons::sandbox_conflict(PublishError::Io("EACCES /srv/secret/root".into())) {
        ManagementError::Conflict(msg) => {
            assert!(
                !msg.contains("EACCES") && !msg.contains("/srv/secret"),
                "sandbox_conflict(Io) leaked internal details: {msg}"
            );
        }
        other => panic!("expected Conflict from sandbox_conflict(Io), got {other:?}"),
    }
    match reasons::sandbox_conflict(PublishError::Journal(
        "no usable library root is configured".into(),
    )) {
        ManagementError::Conflict(msg) => {
            assert!(
                msg.contains("Settings > Library")
                    && !msg.contains("no usable library root is configured")
                    && !msg.contains("earlier change"),
                "expected root-unavailable copy from sandbox_conflict, got: {msg}"
            );
        }
        other => panic!("expected Conflict from sandbox_conflict(Journal), got {other:?}"),
    }
    match publish_error(PublishError::Space {
        root_id: "root-secret-uuid".to_owned(),
        needed: 999_999,
        free: 12,
    }) {
        ServiceError::Conflict { message } => {
            for forbidden in ["root-secret-uuid", "999999", "999_999", "12"] {
                assert!(
                    !message.contains(forbidden),
                    "publish_error(Space) leaked {forbidden}: {message}"
                );
            }
        }
        other => panic!("expected Conflict from publish_error(Space), got {other:?}"),
    }
    match publish_error(PublishError::VerifyMismatch(
        "unexpected frame PRIV changed".into(),
    )) {
        ServiceError::Conflict { message } => {
            assert!(
                !message.contains("PRIV") && message.contains("post-write verification"),
                "publish_error(VerifyMismatch) unexpected copy: {message}"
            );
        }
        other => panic!("expected Conflict from publish_error(VerifyMismatch), got {other:?}"),
    }

    // 2. Plugin InstallError Display scrubbing and failing subprocess spawn in GET /api/v3/plugins.
    let archive_msg =
        InstallError::ArchiveUnreadable("zip error: invalid header at /srv/x".to_owned())
            .to_string();
    assert!(
        !archive_msg.contains("zip error") && !archive_msg.contains("/srv/x"),
        "InstallError::ArchiveUnreadable leaked raw cause: {archive_msg}"
    );
    let io_msg = InstallError::Io("No such file /srv/x".to_owned()).to_string();
    assert!(
        !io_msg.contains("No such file") && !io_msg.contains("/srv/x"),
        "InstallError::Io leaked raw cause: {io_msg}"
    );
    let bad_zip_err = unpack_zip(b"not a zip").unwrap_err().to_string();
    assert!(
        !bad_zip_err.contains("invalid Zip archive") && !bad_zip_err.contains("zip"),
        "unpack_zip leaked raw zip error: {bad_zip_err}"
    );

    let plugin_dir = app.config.plugins_dir().join("broken-spawn");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "[plugin]\n\
         name = \"broken-spawn\"\n\
         version = \"1.0.0\"\n\
         api_version = 2\n\
         command = [\"./missing-bin\"]\n\
         capabilities = [\"purchase_links\"]\n",
    )
    .unwrap();
    app.state().plugins.host().load_all();
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/plugins/broken-spawn",
            &admin_hdr,
            Some(json!({ "enabled": true, "settings": {} })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let last_error = app
        .until("broken-spawn records scrubbed last_error", || async {
            let (status, list) = app.call("GET", "/api/v3/plugins", &admin_hdr, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            list["plugins"]
                .as_array()?
                .iter()
                .find(|p| p["name"] == "broken-spawn")
                .and_then(|p| p["runtime"]["last_error"].as_str())
                .map(str::to_owned)
        })
        .await;
    for forbidden in ["missing-bin", "No such file", "os error", "/"] {
        assert!(
            !last_error.contains(forbidden),
            "GET /api/v3/plugins leaked {forbidden} in last_error: {last_error}"
        );
    }

    // 3. ValidQuery / ValidJson scrubbing across general routes, downloads/upgrade, and me/avatar.
    let (status, query_body) = app
        .call(
            "GET",
            "/api/v3/downloads/tasks?page=notanumber",
            &ada_hdr,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{query_body}");
    assert_eq!(query_body["error"]["code"], "INVALID_INPUT");
    assert_eq!(query_body["error"]["message"], "Invalid query parameters");

    let (status, _, bytes) = app
        .raw_bytes(
            "POST",
            "/api/v3/downloads/upgrade/album",
            &[
                ("authorization", admin.as_str()),
                ("content-type", "application/json"),
            ],
            br#"{"unexpected":"#.to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let upgrade_body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(upgrade_body["error"]["code"], "INVALID_INPUT");
    assert_eq!(upgrade_body["error"]["message"], "Invalid request body");

    // Plain user sending malformed JSON to upgrade still gets 403 (Curator runs before ValidJson).
    let (status, _, _) = app
        .raw_bytes(
            "POST",
            "/api/v3/downloads/upgrade/album",
            &[
                ("authorization", ada.authorization.as_str()),
                ("content-type", "application/json"),
            ],
            br#"{"unexpected":"#.to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Malformed JSON to POST /api/v3/me/avatar scrubs serde rejection.
    let (status, _, bytes) = app
        .raw_bytes(
            "POST",
            "/api/v3/me/avatar",
            &[
                ("authorization", ada.authorization.as_str()),
                ("content-type", "application/json"),
            ],
            br#"{"unexpected":"#.to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let avatar_bad: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(avatar_bad["error"]["code"], "INVALID_INPUT");
    assert_eq!(avatar_bad["error"]["message"], "Invalid request body");

    // >2 MiB (<8 MiB) valid JSON avatar payload must NOT 413 under DefaultBodyLimit.
    let over_5_mib = vec![0u8; 5 * 1024 * 1024 + 1];
    let (status, avatar_big) = app
        .call(
            "POST",
            "/api/v3/me/avatar",
            &ada_hdr,
            Some(json!({
                "content_type": "image/png",
                "image_base64": B64.encode(&over_5_mib),
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "expected 400 decoded-size check (not 413): {avatar_big}"
    );

    // >8 MiB avatar payload must 413 PAYLOAD_TOO_LARGE.
    let over_8_mib = vec![b'a'; 8 * 1024 * 1024 + 128];
    let (status, _, _) = app
        .raw_bytes(
            "POST",
            "/api/v3/me/avatar",
            &[
                ("authorization", ada.authorization.as_str()),
                ("content-type", "application/json"),
            ],
            over_8_mib,
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    app.stop().await;
}
