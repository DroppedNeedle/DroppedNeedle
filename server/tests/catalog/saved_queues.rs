//! Restore an immutable queue across sessions without dropping missing or repeated songs.
use super::common::TestApp;
use axum::http::StatusCode;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_snapshot_survives_retries_and_missing_files() {
    let app = TestApp::start("saved-queue").await;
    let owner = app.login_user("listener").await;
    let header = [("authorization", owner.authorization.as_str())];
    let queues = "/api/v3/playback/queues";
    let id = "00000000-0000-4000-8000-000000000001";
    let path = format!("{queues}/{id}");
    let mut body = json!({"id":id, "name":"Evening", "snapshot":{
        "track_ids":["unavailable","unavailable","elsewhere"], "cursor":1,
        "position_ms":7015, "shuffle_order":[2,1,0], "repeat":"one"
    }});
    let write =
        |revision, queue: &Value| Some(json!({"expected_revision":revision, "queue":queue}));
    let original = body.clone();
    for _ in 0..2 {
        let (status, answer) = app.call("POST", queues, &header, write(0, &body)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    }
    let (status, list) = app.call("GET", queues, &header, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list,
        json!({"revision":1, "queues":[{"id":id,"name":"Evening","track_count":3,"revision":1}]})
    );
    let (status, detail) = app.call("GET", &path, &header, None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail, body);
    // The snapshot retains its occurrence ids while fresh metadata follows the library.
    app.seed(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
        album_artist_id, grouping_source, created_at, updated_at)
        VALUES ('album', 'root', 'album', 'Evening', 'evening',
        '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1);
        INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
        file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title,
        album_title_folded, file_format, ingest_source, imported_at, membership_source)
        VALUES ('elsewhere', 'album', 'root', '/audio/one.flac', 'one.flac', 'hash', 1, 1, '1:1',
        'Song', 'song', 'Evening', 'evening', 'flac', 'scan', 1, 'automatic');",
    )
    .await;
    let page = format!("{path}/entries?expected_revision=1&limit=2");
    let (_, available) = app.call("GET", &page, &header, None).await;
    assert_eq!(available["entries"][0]["track"]["title"], "Song");
    assert_eq!(available["entries"][1]["track"], Value::Null);
    app.seed("INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
        path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title,
        album_title_folded, file_format, ingest_source, imported_at, membership_source, availability)
        VALUES ('unavailable', 'album', 'root', '/audio/old.flac', 'old.flac', 'oldhash', 1, 1, '1:1',
        'Old title', 'old title', 'Evening', 'evening', 'flac', 'scan', 1, 'automatic', 'missing');
        INSERT INTO local_track_aliases(alias, local_track_id, created_at)
        VALUES ('unavailable', 'elsewhere', 1);").await;
    let (status, login) = app.call(
        "POST", "/api/v3/auth/login", &[],
        Some(json!({"username":"listener", "password":"listener-password-1234", "transport":"bearer"})),
    ).await;
    assert_eq!(status, StatusCode::OK, "{login}");
    let second_token = format!("Bearer {}", login["token"].as_str().unwrap());
    let second = [("authorization", second_token.as_str())];
    let (status, first) = app.call("GET", &page, &second, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 3);
    assert_eq!(first["next"], 2);
    assert_eq!(first["entries"][0]["index"], 2);
    assert_eq!(first["entries"][1]["index"], 1);
    assert_eq!(first["entries"][1]["saved_id"], "unavailable");
    assert_eq!(first["entries"][1]["track"]["id"], "elsewhere");
    let (_, last) = app
        .call("GET", &format!("{page}&offset=2"), &second, None)
        .await;
    assert_eq!(last["entries"][0]["index"], 0);
    assert_eq!(last["next"], Value::Null);
    assert_eq!(
        app.call("GET", &format!("{page}&offset=3"), &header, None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let stranger = app.login_user("different-listener").await;
    assert_eq!(
        app.call(
            "GET",
            &page,
            &[("authorization", stranger.authorization.as_str())],
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    body["name"] = json!("Another name");
    assert_eq!(
        app.call("POST", queues, &header, write(0, &body)).await.0,
        StatusCode::CONFLICT
    );
    for (key, invalid) in [
        ("cursor", json!(3)),
        ("shuffle_order", json!([0, 0, 2])),
        ("track_ids", json!(["https://example.org/song"])),
    ] {
        let mut malformed = body.clone();
        malformed["snapshot"][key] = invalid;
        assert_eq!(
            app.call("POST", queues, &header, write(1, &malformed))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    // The largest snapshot is one atomic request, independent of the Subsonic queue limit.
    let large_id = "00000000-0000-4000-8000-000000000002";
    body["id"] = json!(large_id);
    body["snapshot"]["track_ids"] = json!(vec!["local"; 10_000]);
    body["snapshot"]["cursor"] = json!(9999);
    body["snapshot"]["shuffle_order"] = Value::Null;
    assert_eq!(
        app.call("POST", queues, &header, write(1, &body)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.call("GET", &format!("{page}&offset=2"), &header, None)
            .await
            .0,
        StatusCode::OK
    );
    let (status, end) = app
        .call(
            "GET",
            &format!("{queues}/{large_id}/entries?expected_revision=2&offset=9999"),
            &header,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        end["entries"],
        json!([{"index":9999,"saved_id":"local","track":null}])
    );
    assert_eq!(end["next"], Value::Null);
    let (status, boundary) = app
        .call(
            "GET",
            &format!("{queues}/{large_id}/entries?expected_revision=2&offset=99&limit=2"),
            &header,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{boundary}");
    assert_eq!(boundary["entries"][0]["index"], 99);
    assert_eq!(boundary["entries"][1]["index"], 100);
    assert_eq!(boundary["next"], 101);
    body["snapshot"]["track_ids"]
        .as_array_mut()
        .unwrap()
        .push(json!("extra"));
    assert_eq!(
        app.call("POST", queues, &header, write(1, &body)).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, detail) = app
        .call("GET", &format!("{queues}/{large_id}"), &header, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        detail["snapshot"]["track_ids"].as_array().unwrap().len(),
        10_000
    );
    assert_eq!(
        app.call(
            "DELETE",
            &format!("{path}?expected_revision=1"),
            &header,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.call(
            "DELETE",
            &format!("{path}?expected_revision=2"),
            &header,
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.call("GET", &path, &header, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.call("POST", queues, &header, write(0, &original))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.call("GET", &path, &header, None).await.0,
        StatusCode::NOT_FOUND
    );
    app.stop().await;
}
