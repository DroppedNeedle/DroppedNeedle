//! Share links: a trusted user makes one from a Subsonic app, anyone opens
//! it with no account and hears only its songs, also while the OpenSubsonic
//! API is off, and it stops working when it expires, is deleted or shares
//! are turned off.

use axum::http::StatusCode;
use serde_json::Value;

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
    let songs = call(&rig, "tina", &tina, "search3?query=&songCount=5").await;
    let song = &songs["searchResult3"]["song"][0];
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
    // A chat app's link preview says it is one song; with no public address
    // stated there is no full address for its cover.
    assert!(
        html.contains("<meta property=\"og:type\" content=\"music.song\">")
            && html.contains("<meta property=\"og:description\" content=\"Song \u{b7} ")
            && !html.contains("og:image"),
        "{html}"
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
    let album_title = album["shares"]["share"][0]["entry"][0]["album"]
        .as_str()
        .expect("album title");
    for (made, tags) in [
        (
            &album,
            vec![
                "<meta property=\"og:type\" content=\"music.album\">".to_owned(),
                format!("<meta property=\"og:title\" content=\"{album_title}\">"),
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
    use serde_json::json;

    let rig = CompatApp::start("web-shares").await;
    let tina = rig.trusted_secret("tina").await;
    let songs = call(&rig, "tina", &tina, "search3?query=&songCount=5").await;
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
    let (status, _, body) = open(&rig, album_path, &[]).await;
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

/// A Jam's guest link: the host, who may share, makes one; someone with
/// the link and its code joins under a name and suggests songs, which wait
/// for the host's OK, and takes out only their own. They never listen,
/// reach nothing else, and have at most ten songs still to play. Ten wrong
/// codes stop new guests, a new link replaces it, and the host taking a
/// guest off (with their waiting songs), deleting the link from an app or
/// ending the Jam cuts guests off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_jam_guest_link_lets_people_without_an_account_suggest_songs() {
    use droppedneedle_compat::subsonic::ids::decode;
    use serde_json::json;

    let rig = CompatApp::start("jam-guests").await;
    let tina_secret = rig.trusted_secret("tina").await;
    let songs = call(&rig, "tina", &tina_secret, "search3?query=&songCount=5").await;
    let song = |at: usize| {
        let song = &songs["searchResult3"]["song"][at];
        let (_, id) = decode(song["id"].as_str().expect("a song")).expect("song id");
        (id, song["title"].as_str().expect("title").to_owned())
    };
    let ((first, _), (second, second_title)) = (song(0), song(1));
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
    let (status, jam) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/jams",
            &tina,
            Some(json!({"track_ids": [first], "playing_index": 0})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{jam}");
    let jam_id = jam["id"].as_str().expect("jam id").to_owned();
    let link_uri = format!("/api/v3/jams/{jam_id}/guest-link");

    // Off until an admin turns share links on, and only the host's.
    let (status, link) = rig
        .app
        .call_through_busy("GET", &link_uri, &tina, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{link}");
    assert_eq!(
        (&link["can_share"], &link["link"]),
        (&json!(false), &Value::Null)
    );
    let (status, _) = rig
        .app
        .call_through_busy("POST", &link_uri, &tina, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    rig.set_connect_apps(json!({"shares_enabled": true})).await;
    let (status, _) = rig
        .app
        .call_through_busy("POST", &link_uri, &bob, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a plain user makes none");
    let (status, _) = rig
        .app
        .call_through_busy("GET", &link_uri, &bob, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not bob's Jam");

    let (status, link) = rig
        .app
        .call_through_busy("POST", &link_uri, &tina, None)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{link}");
    let code = link["code"].as_str().expect("code").to_owned();
    assert!(
        code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "{code}"
    );
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    assert!(
        link["expires_at"].as_i64().expect("expiry") <= now_ms + 24 * 60 * 60 * 1000,
        "a day at most: {link}"
    );
    let page = link["path"].as_str().expect("path").to_owned();
    let (id, sig) = parts(&page);
    let form = |action: &str| format!("/share/{id}/{action}?sig={sig}");
    let post = |uri: String, body: String, cookie: Option<String>| {
        let rig = &rig;
        async move {
            let mut headers = vec![(
                "content-type",
                "application/x-www-form-urlencoded".to_owned(),
            )];
            if let Some(cookie) = cookie {
                headers.push(("cookie", cookie));
            }
            let headers: Vec<(&str, &str)> = headers
                .iter()
                .map(|(name, value)| (*name, value.as_str()))
                .collect();
            rig.app
                .raw_bytes("POST", &uri, &headers, body.into_bytes())
                .await
        }
    };

    // The link alone asks for a name and the code, and names no Jam.
    let (status, _, body) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let body = String::from_utf8(body).expect("html");
    assert!(
        body.contains("Join a Jam") && !body.contains("tina"),
        "{body}"
    );

    // A wrong code is turned away; the right one sets the guest's cookie.
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let (status, headers, _) = post(form("join"), format!("name=Sam&code={wrong}"), None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers.get("set-cookie").is_none());
    assert!(
        headers["location"]
            .to_str()
            .unwrap_or("")
            .ends_with("&wrong=1")
    );
    let (status, headers, _) = post(form("join"), format!("name=Sam&code={code}"), None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let set = headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|line| line.starts_with("droppedneedle_guest="))
        .expect("the guest's cookie")
        .to_owned();
    assert!(
        set.contains("HttpOnly")
            && set.contains("SameSite=Strict")
            && set.contains(&format!("Path=/share/{id}")),
        "{set}"
    );
    let cookie = set.split(';').next().expect("value").to_owned();
    let as_guest = [("cookie", cookie.as_str())];
    let (status, _, body) = open(&rig, &page, &as_guest).await;
    assert_eq!(status, StatusCode::OK);
    let body = String::from_utf8(body).expect("html");
    assert!(
        body.contains("tina&#39;s Jam") && body.contains("You're Sam"),
        "{body}"
    );

    // A search finds a song to suggest; it waits for the host's OK.
    let query = second_title.replace(' ', "+");
    let (status, _, body) = open(&rig, &format!("{page}&q={query}"), &as_guest).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        String::from_utf8_lossy(&body).contains(&second),
        "the song is offered"
    );
    let (status, _, _) = post(
        form("suggest"),
        format!("track={second}"),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, jam) = rig
        .app
        .call_through_busy("GET", &format!("/api/v3/jams/{jam_id}"), &tina, None)
        .await;
    let suggested = &jam["songs"][1];
    assert_eq!(
        (
            &suggested["track_id"],
            &suggested["state"],
            &suggested["guest_name"]
        ),
        (&json!(second), &json!("suggested"), &json!("Sam")),
        "{jam}"
    );
    let (_, _, body) = open(&rig, &page, &as_guest).await;
    assert!(String::from_utf8_lossy(&body).contains("Waiting for the host"));

    // Only their own song comes out, and they never listen or reach the API.
    let host_song = jam["songs"][0]["item_id"].to_string();
    let theirs = suggested["item_id"].to_string();
    let (status, _, _) = post(
        form("remove"),
        format!("item={host_song}"),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = post(
        form("remove"),
        format!("item={theirs}"),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, jam) = rig
        .app
        .call_through_busy("GET", &format!("/api/v3/jams/{jam_id}"), &tina, None)
        .await;
    assert_eq!(jam["songs"].as_array().map(Vec::len), Some(1), "{jam}");
    let (status, _, _) = open(&rig, &format!("/share/{id}/0?sig={sig}"), &as_guest).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no audio");
    let (status, _, _) = open(&rig, "/api/v3/jams/mine", &as_guest).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The host sees the guest and takes them off: their cookie opens
    // nothing, and their song still waiting for the host goes with them.
    let (status, _, _) = post(
        form("suggest"),
        format!("track={second}"),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, link) = rig
        .app
        .call_through_busy("GET", &link_uri, &tina, None)
        .await;
    let guest_id = link["link"]["guests"][0]["id"].as_i64().expect("guest");
    assert_eq!(link["link"]["guests"][0]["name"], "Sam");
    let (status, _, _) = rig
        .app
        .raw(
            "DELETE",
            &format!("{link_uri}/guests/{guest_id}"),
            &tina,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = post(
        form("suggest"),
        format!("track={second}"),
        Some(cookie.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, jam) = rig
        .app
        .call_through_busy("GET", &format!("/api/v3/jams/{jam_id}"), &tina, None)
        .await;
    assert_eq!(jam["songs"].as_array().map(Vec::len), Some(1), "{jam}");

    // Another guest, each step from an address of its own, as phones at a
    // party are; a form from another site is refused.
    let kim = |client: u8, action: &str, body: String, cookie: Option<String>| {
        let (rig, uri, client) = (&rig, form(action), format!("10.0.1.{client}"));
        async move {
            let mut headers = vec![
                (
                    "content-type",
                    "application/x-www-form-urlencoded".to_owned(),
                ),
                ("x-forwarded-for", client),
            ];
            if let Some(cookie) = cookie {
                headers.push(("cookie", cookie));
            }
            let headers: Vec<(&str, &str)> = headers
                .iter()
                .map(|(name, value)| (*name, value.as_str()))
                .collect();
            rig.app
                .raw_bytes("POST", &uri, &headers, body.into_bytes())
                .await
        }
    };
    let (status, headers, _) = kim(1, "join", format!("name=Kim&code={code}"), None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let kim_cookie = headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|line| line.starts_with("droppedneedle_guest="))
        .and_then(|line| line.split(';').next())
        .expect("Kim's cookie")
        .to_owned();
    let (status, _, _) = rig
        .app
        .raw_bytes(
            "POST",
            &form("suggest"),
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", kim_cookie.as_str()),
                ("sec-fetch-site", "cross-site"),
                ("x-forwarded-for", "10.0.1.2"),
            ],
            format!("track={second}").into_bytes(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a form from another site");

    // Ten wrong codes lock the link, however many addresses they come
    // from; a new link replaces it.
    let from = |client: u8, code: &str| {
        let (rig, uri, client) = (&rig, form("join"), format!("10.0.0.{client}"));
        let body = format!("name=Eve&code={code}").into_bytes();
        async move {
            let headers = [
                ("content-type", "application/x-www-form-urlencoded"),
                ("x-forwarded-for", client.as_str()),
            ];
            rig.app.raw_bytes("POST", &uri, &headers, body).await
        }
    };
    for client in 1..=9 {
        let (status, _, _) = from(client, wrong).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "a wrong code is told so");
    }
    let (status, headers, _) = from(10, &code).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "locked, even to the right code"
    );
    assert!(headers.get("set-cookie").is_none());
    let (_, link) = rig
        .app
        .call_through_busy("GET", &link_uri, &tina, None)
        .await;
    assert_eq!(link["link"]["locked"], true, "{link}");

    // The lock stops new guests only: Kim, already in, suggests on, up to
    // ten songs still to play.
    let kim_page = [("cookie", kim_cookie.as_str())];
    let (status, _, body) = open(&rig, &page, &kim_page).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("You're Kim"));
    for client in 3..=12 {
        let (status, headers, _) = kim(
            client,
            "suggest",
            format!("track={second}"),
            Some(kim_cookie.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(!headers["location"].to_str().unwrap_or("").contains("full"));
    }
    let (status, headers, _) = kim(
        13,
        "suggest",
        format!("track={second}"),
        Some(kim_cookie.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers["location"]
            .to_str()
            .unwrap_or("")
            .ends_with("&full=1"),
        "an eleventh is turned away"
    );
    let (_, jam) = rig
        .app
        .call_through_busy("GET", &format!("/api/v3/jams/{jam_id}"), &tina, None)
        .await;
    assert_eq!(jam["songs"].as_array().map(Vec::len), Some(11), "{jam}");
    let (status, fresh) = rig
        .app
        .call_through_busy("POST", &link_uri, &tina, None)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{fresh}");
    let (status, _, _) = open(&rig, &page, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the old link is gone");

    // An app lists the link with the host's shares, and deleting it there
    // turns it off.
    let fresh_page = fresh["path"].as_str().expect("path").to_owned();
    let (fresh_id, _) = parts(&fresh_page);
    let listed = call(&rig, "tina", &tina_secret, "getShares").await;
    assert!(
        listed
            .to_string()
            .contains(&format!("/share/{fresh_id}?sig=")),
        "{listed}"
    );
    let deleted = call(
        &rig,
        "tina",
        &tina_secret,
        &format!("deleteShare?id={fresh_id}"),
    )
    .await;
    assert_eq!(deleted["status"], "ok", "{deleted}");
    let (_, link) = rig
        .app
        .call_through_busy("GET", &link_uri, &tina, None)
        .await;
    assert_eq!(link["link"], Value::Null, "{link}");

    // Ending the Jam takes its link along.
    let (_, again) = rig
        .app
        .call_through_busy("POST", &link_uri, &tina, None)
        .await;
    let again = again["path"].as_str().expect("path").to_owned();
    let (status, _, _) = rig
        .app
        .raw("POST", &format!("/api/v3/jams/{jam_id}/end"), &tina, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = open(&rig, &again, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.stop().await;
}
