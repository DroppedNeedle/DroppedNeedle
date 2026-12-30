//! Share links: a trusted user makes one from a Subsonic app, anyone opens
//! it with no account and hears only its songs, also while the OpenSubsonic
//! API is off, saves an album to a music service through Soundiiz when
//! the admin turns that on, and it stops working when it expires, is
//! deleted or shares are turned off.

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::compat::{CompatApp, PLAYER, rest};

/// The `subsonic-response` of a Subsonic call by `user` with app password
/// `secret`.
async fn call(rig: &CompatApp, user: &str, secret: &str, call: &str) -> Value {
    let auth = format!("u={user}&p={secret}&v=1.16.1&c=shares&f=json");
    let uri = rest(call, &auth);
    let (status, _, body) =
        crate::common::through_busy(|| rig.app.raw("GET", &uri, &[], None)).await;
    assert_eq!(status, StatusCode::OK, "{call}");
    let parsed: Value = serde_json::from_slice(&body).expect("json answer");
    parsed["subsonic-response"].clone()
}

fn code(answer: &Value) -> i64 {
    answer["error"]["code"].as_i64().unwrap_or(-1)
}

/// A GET with no credentials.
async fn open(
    rig: &CompatApp,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    crate::common::through_busy(|| rig.app.raw("GET", path, headers, None)).await
}

/// A share link's id and signature.
fn parts(url: &str) -> (String, String) {
    let path = &url[url.find("/share/").expect("share link") + "/share/".len()..];
    let (id, sig) = path.split_once("?sig=").expect("signed link");
    (id.to_owned(), sig.to_owned())
}

/// A stand-in for Soundiiz's import endpoint on a free local port: it keeps
/// every body it was sent and answers a link under itself, or one somewhere
/// else for a YouTube Music import. Answers its origin and the bodies.
async fn soundiiz_stub() -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (seen, at) = (bodies.clone(), origin.clone());
    let stub = axum::Router::new().route(
        "/soundiiz/go/import-playlist",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let (seen, at) = (seen.clone(), at.clone());
            async move {
                let mut seen = seen.lock().unwrap();
                let link = if body["destination"] == "ytmusic" {
                    "https://elsewhere.example/go/import-playlist/abc".to_owned()
                } else {
                    format!("{at}/soundiiz/go/import-playlist/link{}", seen.len())
                };
                seen.push(body);
                let expires = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 86_400;
                axum::Json(json!({"status": "success", "nbTracks": 1, "shareUrl": link, "expiresAt": expires}))
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    (origin, bodies)
}

/// A "Save to" press for `to` on the page at `page`.
async fn save(
    rig: &CompatApp,
    page: &str,
    to: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let body = format!("to={to}").into_bytes();
    let headers = [("content-type", "application/x-www-form-urlencoded")];
    crate::common::through_busy(|| rig.app.raw_bytes("POST", page, &headers, body.clone())).await
}

/// Who may download library files, as the admin sets it.
async fn set_download_access(rig: &CompatApp, who: &str) {
    let admin = rig.app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let (status, mut security) = rig
        .app
        .call_through_busy("GET", "/api/v3/settings/security", &admin, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{security}");
    security["library_download_access"] = serde_json::json!(who);
    let (status, saved) = rig
        .app
        .call_through_busy("PUT", "/api/v3/settings/security", &admin, Some(security))
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_link_plays_only_its_songs_until_it_closes() {
    let rig = CompatApp::start("shares").await;
    let tina = rig.trusted_secret("tina").await;
    let songs = call(&rig, "tina", &tina, "search3?query=&songCount=50").await;
    let song = songs["searchResult3"]["song"]
        .as_array()
        .and_then(|songs| songs.iter().find(|song| song["genre"].is_string()))
        .expect("a song with a genre");
    let song_id = song["id"].as_str().expect("a song").to_owned();
    let album_id = song["albumId"].as_str().expect("its album").to_owned();

    // Off until an admin turns it on.
    let refused = call(&rig, "tina", &tina, &format!("createShare?id={song_id}")).await;
    assert_eq!(code(&refused), 50, "{refused}");
    rig.set_connect_apps(serde_json::json!({"shares_enabled": true}))
        .await;

    // A plain user can't make one.
    let refused = call(
        &rig,
        PLAYER,
        &rig.secret,
        &format!("createShare?id={song_id}"),
    )
    .await;
    assert_eq!(code(&refused), 50, "{refused}");

    // An expiry past the admin's longest is cut to it.
    let far = 4_102_444_800_000_i64; // 2100
    let made = call(
        &rig,
        "tina",
        &tina,
        &format!("createShare?id={song_id}&description=%3Cb%3Ehi%3C%2Fb%3E&expires={far}"),
    )
    .await;
    assert_eq!(made["status"], "ok", "{made}");
    let share = &made["shares"]["share"][0];
    let share_id = share["id"].as_str().expect("share id").to_owned();
    assert_eq!(share["entry"].as_array().map(Vec::len), Some(1), "{share}");
    assert_eq!(share["entry"][0]["id"], song_id.as_str());
    assert_eq!(share["username"], "tina");
    assert!(
        share["expires"].as_str().expect("expires") < "2100",
        "{share}"
    );
    let (id, sig) = parts(share["url"].as_str().expect("url"));
    let page = format!("/share/{id}?sig={sig}");
    let song_at = |index: usize| format!("/share/{id}/{index}?sig={sig}");

    // Anyone opens the page, with no credentials; text is escaped and
    // nothing can run.
    let (status, headers, body) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).expect("html");
    assert!(html.contains("&lt;b&gt;hi&lt;/b&gt;"), "{html}");
    // The page and a chat app's link preview say it is one song, and its
    // genre; with no public address stated there is no full address for its
    // cover.
    let genre = song["genre"].as_str().expect("the song's genre");
    let line = format!(
        "<meta property=\"og:description\" content=\"Song \u{b7} {} \u{b7} {genre}\">",
        song["artist"].as_str().expect("its artist"),
    );
    assert!(
        html.contains("<meta property=\"og:type\" content=\"music.song\">")
            && html.contains(&line)
            && html.contains(&format!("<p class=cap>Song \u{b7} {genre}</p>"))
            && !html.contains("og:image"),
        "{line}: {html}"
    );
    assert!(!html.contains("<b>hi"), "{html}");
    // One inline script runs, allowed by its hash; with nothing for it to
    // fetch, and with scripts off the song keeps the browser's own player.
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'"), "{policy}");
    assert!(!policy.contains("connect-src"), "{policy}");
    assert!(
        policy.contains("require-trusted-types-for 'script'"),
        "{policy}"
    );
    assert_eq!(html.matches("<script").count(), 1, "{html}");
    let script = html
        .split_once("<script>")
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .expect("the page's script")
        .0;
    let script_hash = {
        use base64::Engine as _;
        use sha2::{Digest as _, Sha256};
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(script.as_bytes()))
    };
    assert!(
        policy.contains(&format!("script-src 'sha256-{script_hash}';")),
        "{policy}"
    );
    assert!(html.contains("<audio controls"), "{html}");
    // Every font the page names is served under /share/, which is all a
    // link needs; nothing else is.
    let fonts: Vec<&str> = html
        .split("url(fonts/")
        .skip(1)
        .filter_map(|rest| rest.split_once(')').map(|(name, _)| name))
        .collect();
    assert_eq!(fonts.len(), 4, "{html}");
    for font in fonts {
        let (status, headers, body) = open(&rig, &format!("/share/fonts/{font}"), &[]).await;
        assert_eq!(status, StatusCode::OK, "{font}");
        assert_eq!(headers["content-type"], "font/woff2", "{font}");
        assert!(body.starts_with(b"wOF2"), "{font}");
    }
    let (status, _, _) = open(&rig, "/share/fonts/other.woff2", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Each song links to a search for it in the streaming services.
    for search in [
        "https://open.spotify.com/search/",
        "https://music.apple.com/search?term=",
        "https://music.youtube.com/search?q=",
        "https://www.deezer.com/search/",
    ] {
        assert!(html.contains(search), "{search}: {html}");
    }
    assert!(html.contains("rel=\"noopener noreferrer\""), "{html}");
    let words = format!(
        "{} {}",
        song["artist"].as_str().expect("artist"),
        song["title"].as_str().expect("title")
    );
    let query: String = words
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect();
    let deezer = format!("href=\"https://www.deezer.com/search/{query}\"");
    assert!(html.contains(&deezer), "{deezer}: {html}");

    // The song streams with ranges and its length, HEAD answers its
    // headers only, and nothing past it opens.
    let (status, headers, body) = open(&rig, &song_at(0), &[]).await;
    assert_eq!(status, StatusCode::OK);
    let length = headers["content-length"].to_str().unwrap().to_owned();
    assert_eq!(length, body.len().to_string());
    let (status, _, body) = open(&rig, &song_at(0), &[("range", "bytes=0-9")]).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body.len(), 10);
    let first = song_at(0);
    let (status, headers, body) =
        crate::common::through_busy(|| rig.app.raw("HEAD", &first, &[], None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-length"].to_str().unwrap(), length);
    assert!(body.is_empty());
    let (status, _, _) = open(&rig, &song_at(1), &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A link with a changed id or signature, or one that does not decode,
    // opens nothing and answers an empty 404.
    let other_id = id.parse::<i64>().unwrap() + 1;
    for wrong in [
        format!("/share/{other_id}?sig={sig}"),
        format!("/share/{id}?sig={}", "0".repeat(sig.len())),
        format!("/share/{id}"),
        format!("/share/{id}?sig={sig}&sig={sig}"),
        format!("/share/%FF?sig={sig}"),
        format!("/share/{id}/x?sig={sig}"),
    ] {
        let (status, _, body) = open(&rig, &wrong, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{wrong}");
        assert!(body.is_empty(), "{wrong}");
    }
    let (status, _, body) =
        crate::common::through_busy(|| rig.app.raw("POST", &page, &[], None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty(), "a wrong method names no server");

    // Its owner sees the visit; someone else sees nothing of it and can't
    // change or delete it.
    let listed = call(&rig, "tina", &tina, "getShares").await;
    assert_eq!(listed["shares"]["share"][0]["visitCount"], 1, "{listed}");
    assert_eq!(listed["shares"]["share"][0]["url"], share["url"]);
    let theirs = call(&rig, PLAYER, &rig.secret, "getShares").await;
    assert_eq!(theirs["shares"]["share"], serde_json::json!([]), "{theirs}");
    let refused = call(
        &rig,
        PLAYER,
        &rig.secret,
        &format!("deleteShare?id={share_id}"),
    )
    .await;
    assert_eq!(code(&refused), 70, "{refused}");
    let other = rig.trusted_secret("theo").await;
    let refused = call(
        &rig,
        "theo",
        &other,
        &format!("updateShare?id={share_id}&description=mine"),
    )
    .await;
    assert_eq!(code(&refused), 70, "{refused}");

    // A whole album can be shared, and an expiry of 0 means the longest.
    let album = call(
        &rig,
        "tina",
        &tina,
        &format!("createShare?id={album_id}&expires=0"),
    )
    .await;
    assert_eq!(album["status"], "ok", "{album}");
    assert!(
        !album["shares"]["share"][0]["entry"]
            .as_array()
            .expect("songs")
            .is_empty(),
        "{album}"
    );
    // One album shared is an album; a song and an album are picked songs.
    let picked = call(
        &rig,
        "tina",
        &tina,
        &format!("createShare?id={song_id}&id={album_id}"),
    )
    .await;
    // With no description, the album's preview is named after it; the
    // page knows what kind of share it shows.
    let album_entries = album["shares"]["share"][0]["entry"]
        .as_array()
        .expect("album entries");
    let album_title = album_entries[0]["album"].as_str().expect("album title");
    let album_genre = album_entries
        .iter()
        .filter_map(|entry| entry["genre"].as_str().map(str::trim))
        .filter(|g| !g.is_empty())
        .fold(Vec::<(&str, usize)>::new(), |mut counts, name| {
            if let Some((_, count)) = counts
                .iter_mut()
                .find(|(seen, _)| seen.eq_ignore_ascii_case(name))
            {
                *count += 1;
            } else {
                counts.push((name, 1));
            }
            counts
        })
        .into_iter()
        .rev()
        .max_by_key(|(_, count)| *count)
        .map(|(name, _)| name)
        .expect("an album genre");
    for (made, tags) in [
        (
            &album,
            vec![
                "<meta property=\"og:type\" content=\"music.album\">".to_owned(),
                format!("<meta property=\"og:title\" content=\"{album_title}\">"),
                format!(" \u{b7} {album_genre}\">"),
                format!("\u{b7} {album_genre} \u{b7}"),
                "<body class=k-album>".to_owned(),
            ],
        ),
        (
            &picked,
            vec![
                "<meta property=\"og:type\" content=\"website\">".to_owned(),
                "<body class=k-songs>".to_owned(),
            ],
        ),
    ] {
        let (made_id, made_sig) = parts(made["shares"]["share"][0]["url"].as_str().expect("url"));
        let (status, _, body) = open(&rig, &format!("/share/{made_id}?sig={made_sig}"), &[]).await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8(body).expect("html");
        for tag in tags {
            assert!(html.contains(&tag), "{tag}: {html}");
        }
    }

    // Expired: closed.
    rig.app
        .seed(&format!(
            "UPDATE compat_shares SET expires_at = 1 WHERE id = {id}"
        ))
        .await;
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let changed = call(
        &rig,
        "tina",
        &tina,
        &format!("updateShare?id={share_id}&expires={far}"),
    )
    .await;
    assert_eq!(changed["status"], "ok", "{changed}");
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::OK);

    // Its owner no longer trusted: closed, and back when trusted again.
    rig.app
        .seed("UPDATE auth_users SET role = 'user' WHERE username = 'tina'")
        .await;
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.app
        .seed("UPDATE auth_users SET role = 'trusted' WHERE username = 'tina'")
        .await;
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::OK);

    // Its owner no longer allowed to download: closed, and nobody it
    // excludes can share, since a link hands out the original files.
    set_download_access(&rig, "admin").await;
    let (status, _, _) = open(&rig, &song_at(0), &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let refused = call(&rig, "tina", &tina, &format!("createShare?id={song_id}")).await;
    assert_eq!(code(&refused), 50, "{refused}");
    set_download_access(&rig, "everyone").await;

    // The admin's longest time lowered: links made longer ago close.
    rig.app
        .seed(&format!(
            "UPDATE compat_shares SET created_at = created_at - 2 * 86400000 WHERE id = {id}"
        ))
        .await;
    rig.set_connect_apps(serde_json::json!({"share_max_days": 1}))
        .await;
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.set_connect_apps(serde_json::json!({"share_max_days": 365}))
        .await;

    // The OpenSubsonic API turned off: links still open.
    rig.set_connect_apps(serde_json::json!({"subsonic_enabled": false}))
        .await;
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = open(&rig, &song_at(0), &[]).await;
    assert_eq!(status, StatusCode::OK);
    rig.set_connect_apps(serde_json::json!({"subsonic_enabled": true}))
        .await;

    // Shares turned off: closed, and back when turned on again.
    rig.set_connect_apps(serde_json::json!({"shares_enabled": false}))
        .await;
    // The fonts too, so an instance with shares off shows nothing there.
    for closed in [page.as_str(), &song_at(0), "/share/fonts/inter.woff2"] {
        let (status, _, body) = open(&rig, closed, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{closed}");
        assert!(body.is_empty(), "{closed}");
    }
    rig.set_connect_apps(serde_json::json!({"shares_enabled": true}))
        .await;

    // A shared local file removed from disk returns empty 404 (no plugin is
    // enabled here; the non-vacuous no-plugin-fallback proof lives in
    // `compat_adapters::unscoped_share_audio_never_falls_back_to_plugin`).
    let (_, raw_song_id) =
        droppedneedle_compat::subsonic::ids::decode(&song_id).expect("subsonic song id");
    let song_path: String = rig
        .app
        .db()
        .query_row(
            "SELECT file_path FROM local_tracks WHERE id = ?1",
            [raw_song_id],
            |row| row.get::<_, String>(0),
        )
        .expect("song path reads");
    std::fs::remove_file(&song_path).expect("remove shared file on disk");
    let (status, _, body) = open(&rig, &song_at(0), &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty(), "missing shared file returns empty 404");

    // Deleted: closed for good, and a later share never takes its id, so
    // the old link never opens someone else's songs.
    let newest = album["shares"]["share"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for gone in [&newest, &share_id] {
        let deleted = call(&rig, "tina", &tina, &format!("deleteShare?id={gone}")).await;
        assert_eq!(deleted["status"], "ok", "{deleted}");
    }
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let later = call(&rig, "theo", &other, &format!("createShare?id={song_id}")).await;
    let later_id = later["shares"]["share"][0]["id"]
        .as_str()
        .expect("id")
        .to_owned();
    assert_ne!(later_id, newest, "{later}");
    assert_ne!(later_id, share_id, "{later}");

    rig.stop().await;
}

/// The web app's share links: off and refused until an admin turns shares
/// on, refused for a plain user, then a trusted user shares a song and an
/// album with the OpenSubsonic API off, lists them with their links, which
/// open, and deletes one, which stops opening. Nobody else deletes theirs,
/// and turning shares off refuses new ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_web_app_makes_lists_and_deletes_share_links() {
    use droppedneedle_compat::subsonic::ids::decode;

    let (soundiiz, sent) = soundiiz_stub().await;
    let rig = CompatApp::start_with("web-shares", crate::common::outbound_at(&soundiiz)).await;
    let tina_secret = rig.trusted_secret("tina").await;
    let songs = call(&rig, "tina", &tina_secret, "search3?query=&songCount=5").await;
    let song = &songs["searchResult3"]["song"][0];
    let (_, song_id) = decode(song["id"].as_str().expect("a song")).expect("song id");
    let (_, album_id) = decode(song["albumId"].as_str().expect("its album")).expect("album id");
    let (status, signed_in) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": "tina",
                "password": "tina-password-1234",
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    let tina = format!("Bearer {}", signed_in["token"].as_str().expect("token"));
    let tina = [("authorization", tina.as_str())];
    let bob = rig.app.login_user("bob").await;
    let bob = [("authorization", bob.authorization.as_str())];

    let (status, mine) = rig
        .app
        .call_through_busy("GET", "/api/v3/me/shares", &tina, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["can_share"], false, "off until an admin turns it on");
    let song_share = json!({"kind": "track", "id": song_id});
    let (status, _) = rig
        .app
        .call_through_busy("POST", "/api/v3/me/shares", &tina, Some(song_share.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    rig.set_connect_apps(json!({"shares_enabled": true, "subsonic_enabled": false}))
        .await;
    let (status, _) = rig
        .app
        .call_through_busy("POST", "/api/v3/me/shares", &bob, Some(song_share.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a plain user can't share");

    let (status, made) = rig
        .app
        .call_through_busy("POST", "/api/v3/me/shares", &tina, Some(song_share))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["song_count"], 1, "{made}");
    assert_eq!(made["title"], song["title"], "{made}");
    let path = made["path"].as_str().expect("path").to_owned();
    let (status, _, _) = open(&rig, &path, &[]).await;
    assert_eq!(status, StatusCode::OK, "the link opens");

    let (status, album) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/me/shares",
            &tina,
            Some(json!({"kind": "album", "id": album_id})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{album}");
    assert!(album["song_count"].as_u64().unwrap_or(0) >= 1, "{album}");
    assert_eq!(album["title"], song["album"], "named for its album");

    // With a public address stated, the album's link preview names it, says
    // what it is and shows its cover at the preview's size.
    let admin = rig.app.login_admin().await;
    let (status, saved) = rig
        .app
        .call_through_busy(
            "PUT",
            "/api/v3/settings/public-address",
            &[("authorization", admin.as_str())],
            Some(json!({"origins": ["https://music.example.test"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let album_path = album["path"].as_str().expect("path");
    let (album_id_part, album_sig) = parts(album_path);
    let (status, page_headers, body) = open(&rig, album_path, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).expect("html");
    let cover = format!("/share/{album_id_part}/0/cover?sig={album_sig}");
    for tag in [
        format!(
            "<meta property=\"og:title\" content=\"{}\">",
            song["album"].as_str().expect("album title")
        ),
        "<meta property=\"og:description\" content=\"Album \u{b7} ".to_owned(),
        format!(
            "<meta property=\"og:image\" content=\"https://music.example.test{cover}&amp;size=500\">"
        ),
        "<meta name=\"twitter:card\" content=\"summary_large_image\">".to_owned(),
    ] {
        assert!(html.contains(&tag), "{tag}: {html}");
    }
    let (status, headers, _) = open(&rig, &format!("{cover}&size=500"), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("image/"),
        "{headers:?}"
    );
    // "Save to" is OFF by default in both ConnectApps and compat::subsonic::Settings:
    // no buttons, strict form-action 'none', and POST returns empty 404 with 0 calls.
    assert!(
        !droppedneedle_kernel::runtime_config::sections::ConnectApps::default().share_saves_enabled,
        "ConnectApps::default().share_saves_enabled must be false"
    );
    assert!(
        !droppedneedle_compat::subsonic::Settings::default().share_saves_enabled,
        "compat::subsonic::Settings::default().share_saves_enabled must be false"
    );
    assert!(
        !html.contains("Save to"),
        "default OFF hides Save to: {html}"
    );
    let default_policy = page_headers["content-security-policy"].to_str().unwrap();
    assert!(
        default_policy.contains("form-action 'none';") && !default_policy.contains("soundiiz.com"),
        "default OFF must keep form-action 'none': {default_policy}"
    );
    let (status, _, body) = save(&rig, album_path, "spotify").await;
    assert_eq!((status, body.is_empty()), (StatusCode::NOT_FOUND, true));
    assert_eq!(sent.lock().unwrap().len(), 0);

    // Turning share_saves_enabled ON shows the form and widens CSP on album shares,
    // while song shares keep form-action 'none' and reject POST with empty 404.
    rig.set_connect_apps(json!({"share_saves_enabled": true}))
        .await;
    let (_, song_headers, song_body) = open(&rig, &path, &[]).await;
    let song_html = String::from_utf8(song_body).expect("song html");
    assert!(!song_html.contains("Save to"), "{song_html}");
    let song_policy = song_headers["content-security-policy"].to_str().unwrap();
    assert!(
        song_policy.contains("form-action 'none';") && !song_policy.contains("soundiiz.com"),
        "song share must keep form-action 'none': {song_policy}"
    );
    let (status, _, _) = save(&rig, &path, "spotify").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, page_headers, body) = open(&rig, album_path, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).expect("html");
    let form =
        format!("<form class=\"o save\" method=post action=\"{album_id_part}?sig={album_sig}\">");
    assert!(
        html.contains(&form)
            && html
                .contains("<button type=submit name=to value=applemusicapp>Apple Music</button>")
            && html.contains("Opens Soundiiz, a separate service"),
        "{html}"
    );
    let policy = page_headers["content-security-policy"].to_str().unwrap();
    assert!(
        policy.contains("form-action 'self' https://soundiiz.com;")
            && policy.matches("form-action").count() == 1,
        "{policy}"
    );

    // Content-Type enforcement: JSON or missing header rejected with empty 404 and 0 calls;
    // application/x-www-form-urlencoded with charset parameter is accepted.
    for bad_headers in [vec![("content-type", "application/json")], vec![]] {
        let (status, _, body) = crate::common::through_busy(|| {
            rig.app
                .raw_bytes("POST", album_path, &bad_headers, b"to=spotify".to_vec())
        })
        .await;
        assert_eq!(
            (status, body.is_empty()),
            (StatusCode::NOT_FOUND, true),
            "rejected headers={bad_headers:?}"
        );
    }
    assert_eq!(sent.lock().unwrap().len(), 0);

    // A press (with `; charset=UTF-8` parameter) sends the album's songs,
    // with a song's ISRC from its tags, and answers a 303 to Soundiiz's link.
    let tagged = song["title"].as_str().expect("title").replace('\'', "''");
    rig.app
        .seed(format!(
            "INSERT INTO local_track_edition_tags (local_track_id, isrcs) \
             SELECT id, 'gbaaa2600001' FROM local_tracks WHERE title = '{tagged}' \
             ON CONFLICT(local_track_id) DO UPDATE SET isrcs = excluded.isrcs"
        ))
        .await;
    let (status, headers, _) = crate::common::through_busy(|| {
        rig.app.raw_bytes(
            "POST",
            album_path,
            &[(
                "content-type",
                "Application/X-WWW-Form-Urlencoded; charset=UTF-8",
            )],
            b"to=spotify".to_vec(),
        )
    })
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let link = format!("{soundiiz}/soundiiz/go/import-playlist/link0");
    assert_eq!(headers["location"], link.as_str());
    {
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (
                &sent[0]["title"],
                &sent[0]["sourceName"],
                &sent[0]["destination"]
            ),
            (&album["title"], &json!("DroppedNeedle"), &json!("spotify"))
        );
        let list = sent[0]["tracklist"].as_array().expect("tracklist");
        assert_eq!(Some(list.len() as u64), album["song_count"].as_u64());
        let one = list
            .iter()
            .find(|item| item["title"] == song["title"])
            .expect("the tagged song");
        assert_eq!(
            (&one["artists"], &one["isrc"]),
            (&song["artist"], &json!("GBAAA2600001"))
        );
    }
    // The link serves every press until it nears its end, so a second press
    // makes no call; Other lets the visitor pick on Soundiiz.
    let (_, headers, _) = save(&rig, album_path, "spotify").await;
    assert_eq!(headers["location"], link.as_str());
    let (status, _, _) = save(&rig, album_path, "other").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert!(sent.lock().unwrap()[1].get("destination").is_none());

    // Renaming the share via updateShare busts the cached link and sends the new title.
    rig.set_connect_apps(json!({"subsonic_enabled": true}))
        .await;
    let renamed = call(
        &rig,
        "tina",
        &tina_secret,
        &format!("updateShare?id={album_id_part}&description=Renamed+Crate"),
    )
    .await;
    assert_eq!(renamed["status"], "ok", "{renamed}");
    rig.set_connect_apps(json!({"subsonic_enabled": false}))
        .await;
    let (status, headers, _) = save(&rig, album_path, "spotify").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        format!("{soundiiz}/soundiiz/go/import-playlist/link2").as_str()
    );
    assert_eq!(sent.lock().unwrap().len(), 3);
    assert_eq!(sent.lock().unwrap()[2]["title"], "Renamed Crate");

    // A link off Soundiiz's import address is never followed: the page
    // again, saying so. A press naming no known service, or on a wrong
    // signature, is the empty 404 and sends nothing.
    let (status, _, body) = save(&rig, album_path, "ytmusic").await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("Soundiiz didn&#39;t answer"), "{html}");
    let wrong = format!("/share/{album_id_part}?sig={}", "0".repeat(album_sig.len()));
    for (at, to) in [(album_path, "tidal"), (wrong.as_str(), "spotify")] {
        let (status, _, body) = save(&rig, at, to).await;
        assert_eq!(
            (status, body.is_empty()),
            (StatusCode::NOT_FOUND, true),
            "{to}"
        );
    }
    assert_eq!(sent.lock().unwrap().len(), 4);

    // An album share whose tracks have all left the library shows no Save to form,
    // keeps form-action 'none', and refuses POST with empty 404 and 0 calls.
    rig.app
        .seed(format!(
            "DELETE FROM compat_share_tracks WHERE share_id = {album_id_part}"
        ))
        .await;
    let (status, empty_headers, empty_body) = open(&rig, album_path, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let empty_html = String::from_utf8(empty_body).unwrap();
    assert!(!empty_html.contains("Save to"), "{empty_html}");
    let empty_policy = empty_headers["content-security-policy"].to_str().unwrap();
    assert!(
        empty_policy.contains("form-action 'none';") && !empty_policy.contains("soundiiz.com"),
        "empty album share must keep form-action 'none': {empty_policy}"
    );
    let (status, _, body) = save(&rig, album_path, "spotify").await;
    assert_eq!((status, body.is_empty()), (StatusCode::NOT_FOUND, true));
    assert_eq!(sent.lock().unwrap().len(), 4);

    // Turned off again, the page has no buttons and a press is empty 404.
    rig.set_connect_apps(json!({"share_saves_enabled": false}))
        .await;
    let (status, _, body) = save(&rig, album_path, "spotify").await;
    assert_eq!((status, body.is_empty()), (StatusCode::NOT_FOUND, true));

    let (status, _) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/me/shares",
            &tina,
            Some(json!({"kind": "album", "id": "no-such-album"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, mine) = rig
        .app
        .call_through_busy("GET", "/api/v3/me/shares", &tina, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["can_share"], true, "{mine}");
    assert_eq!(mine["shares"].as_array().map(Vec::len), Some(2), "{mine}");

    let id = made["id"].as_i64().expect("id");
    let (status, _) = rig
        .app
        .call_through_busy("DELETE", &format!("/api/v3/me/shares/{id}"), &bob, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not bob's to delete");
    let (status, _, _) = rig
        .app
        .raw("DELETE", &format!("/api/v3/me/shares/{id}"), &tina, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = open(&rig, &path, &[]).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a deleted link stops opening"
    );

    rig.set_connect_apps(json!({"shares_enabled": false})).await;
    let (status, _) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/me/shares",
            &tina,
            Some(json!({"kind": "track", "id": song_id})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "shares off");
    rig.stop().await;
}
