//! Jam guest links over HTTP: every refusal is the same empty 404, writes
//! enforce the session origin check and exact `application/json`, cookies keep
//! their flags and base path, the bare page and `now` leak no accounts or
//! other guests, and the host routes stay closed to API keys, members,
//! admins outside the Jam, and hosts who may not share.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use serde_json::{Value, json};

use crate::common::TestApp;
use crate::common::compat::CompatApp;

const HOST: &str = "music.lan:8688";
const ORIGIN: &str = "http://music.lan:8688";
const JSON_HDRS: [(&str, &str); 3] = [
    ("host", HOST),
    ("origin", ORIGIN),
    ("content-type", "application/json"),
];

fn cookie_line(headers: &HeaderMap, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|raw| raw.starts_with(&prefix))
        .map(str::to_owned)
}

fn assert_guest_headers(headers: &HeaderMap, why: &str) {
    for (name, want) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex"),
    ] {
        assert_eq!(
            headers.get(name).and_then(|v| v.to_str().ok()),
            Some(want),
            "{why}: {name}"
        );
    }
}

fn assert_empty_404(res: &(StatusCode, HeaderMap, Vec<u8>), why: &str) {
    assert_eq!(res.0, StatusCode::NOT_FOUND, "{why}");
    assert!(
        res.2.is_empty(),
        "{why}: {:?}",
        String::from_utf8_lossy(&res.2)
    );
    assert!(res.1.get(header::ALLOW).is_none(), "{why}: Allow on 404");
    assert!(res.1.get("x-request-id").is_some(), "{why}: no request id");
    assert_guest_headers(&res.1, why);
}

struct Client<'a>(&'a TestApp);

impl<'a> Client<'a> {
    async fn raw(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        peer: Option<SocketAddr>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b
            .body(body.map_or_else(Body::empty, |d| Body::from(d.to_vec())))
            .expect("request");
        if let Some(addr) = peer {
            req.extensions_mut().insert(ConnectInfo(addr));
        }
        let res = self.0.request(req).await;
        let (status, res_headers) = (res.status(), res.headers().clone());
        let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec();
        (status, res_headers, bytes)
    }

    async fn req(
        &self,
        method: &str,
        uri: &str,
        hdrs: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        self.raw(method, uri, hdrs, body, None).await
    }

    async fn call_ok(&self, method: &str, uri: &str, auth: &str, body: Option<Value>) -> Value {
        let (st, val) = self
            .0
            .call(method, uri, &[("authorization", auth)], body)
            .await;
        assert!(st.is_success(), "{method} {uri} -> {st}: {val}");
        val
    }

    async fn set_role(&self, admin: &str, user_id: &str, role: &str) {
        self.call_ok(
            "PUT",
            &format!("/api/v3/admin/users/{user_id}/role"),
            admin,
            Some(json!({ "role": role })),
        )
        .await;
    }

    async fn set_download_access(&self, admin: &str, who: &str) {
        let auth = [("authorization", admin)];
        let (_, mut sec) = self
            .0
            .call_through_busy("GET", "/api/v3/settings/security", &auth, None)
            .await;
        sec["library_download_access"] = json!(who);
        let (st, b) = self
            .0
            .call_through_busy("PUT", "/api/v3/settings/security", &auth, Some(sec))
            .await;
        assert_eq!(st, StatusCode::OK, "{b}");
    }
}

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jam_guest_links_keep_the_gate_origin_cookie_and_host_boundaries() {
    let rig = CompatApp::start("jam_guests_http").await;
    let c = Client(&rig.app);
    let admin = rig.app.login_admin().await;

    let tracks = c
        .call_ok("GET", "/api/v3/library/tracks?limit=5", &admin, None)
        .await;
    let items = tracks["items"].as_array().expect("tracks");
    let track_a = items[0]["id"].as_str().unwrap().to_owned();
    let track_b = items[1]["id"].as_str().unwrap().to_owned();
    let track_b_title = items[1]["title"].as_str().unwrap().to_owned();

    let host = rig.app.login_user("tina").await;
    let member = rig.app.login_user("bob").await;
    for (id, name) in [
        (&host.user_id, "Tina Host"),
        (&member.user_id, "Bob Member"),
    ] {
        rig.app
            .seed_with(
                "UPDATE auth_users SET display_name = ?2, display_name_chosen = 1 WHERE id = ?1",
                rusqlite::params![id, name],
            )
            .await;
    }
    c.set_role(&admin, &host.user_id, "trusted").await;

    let full_key = c
        .call_ok(
            "POST",
            "/api/v3/admin/api-keys",
            &admin,
            Some(json!({"name": "full", "scope": "full_access"})),
        )
        .await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    rig.set_connect_apps(json!({ "shares_enabled": true }))
        .await;
    let started = c
        .call_ok(
            "POST",
            "/api/v3/jam",
            &host.authorization,
            Some(json!({
                "track_ids": [track_a], "player": "host-tab", "position_ms": 0,
                "is_playing": true, "user_ids": [member.user_id],
            })),
        )
        .await;
    let jam_id = started["id"].as_str().unwrap().to_owned();
    let playing_id = started["playing"]["song_id"].as_i64().unwrap();
    c.call_ok(
        "PATCH",
        "/api/v3/jam",
        &host.authorization,
        Some(json!({"name": "Secret Kitchen Jam"})),
    )
    .await;
    c.call_ok(
        "POST",
        &format!("/api/v3/jam/invites/{jam_id}"),
        &member.authorization,
        None,
    )
    .await;

    // Host routes stay closed to API keys, members, and admins outside the Jam.
    for method in ["GET", "POST", "DELETE"] {
        for (who, hdr, want) in [
            (
                "full_access key",
                ("x-api-key", full_key.as_str()),
                StatusCode::FORBIDDEN,
            ),
            (
                "admin outside Jam",
                ("authorization", admin.as_str()),
                StatusCode::NOT_FOUND,
            ),
            (
                "member",
                ("authorization", member.authorization.as_str()),
                StatusCode::FORBIDDEN,
            ),
        ] {
            let (st, b) = rig
                .app
                .call(method, "/api/v3/jam/guests", &[hdr], None)
                .await;
            assert_eq!(st, want, "{who} {method}: {b}");
        }
    }

    assert!(
        c.call_ok("GET", "/api/v3/jam/guests", &host.authorization, None)
            .await["link"]
            .is_null()
    );
    let opened = c
        .call_ok("POST", "/api/v3/jam/guests", &host.authorization, None)
        .await;
    let path = opened["link"]["path"].as_str().unwrap().to_owned();
    let code = opened["link"]["code"].as_str().unwrap().to_owned();
    let sig = path.split_once("?sig=").unwrap().1.to_owned();
    assert_eq!(
        (code.len(), sig.len(), &opened["link"]["guests_wait"]),
        (6, 32, &json!(false))
    );
    assert!(code.chars().all(|ch| ch.is_ascii_digit()));

    let door_in_db: String = rig
        .app
        .db()
        .query_row(
            "SELECT guest_door FROM catalog_jams WHERE id = ?1",
            [&jam_id],
            |r| r.get(0),
        )
        .unwrap();
    let jam_json = c
        .call_ok("GET", "/api/v3/jam", &host.authorization, None)
        .await
        .to_string();
    assert!(!jam_json.contains(&door_in_db) && !jam_json.contains(&code));

    // Bare page names neither Jam, host, nor accounts; carries strict CSP; HEAD empty.
    let (st, hdrs, body) = c.req("GET", &path, &[("host", HOST)], None).await;
    assert_eq!(st, StatusCode::OK);
    assert_guest_headers(&hdrs, "bare page");
    let html = String::from_utf8(body).unwrap();
    for secret in ["Secret Kitchen Jam", "Tina Host", "Bob Member", "tina"] {
        assert!(!html.contains(secret), "bare page leaked {secret}");
    }
    assert!(html.contains("This page needs JavaScript."));
    let csp = hdrs
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    for rule in [
        "default-src 'none'",
        "connect-src 'self'",
        "font-src 'self'",
        "frame-ancestors 'none'",
        "form-action 'none'",
        "require-trusted-types-for 'script'",
    ] {
        assert!(csp.contains(rule), "missing {rule}");
    }
    let (st, _, head) = c.req("HEAD", &path, &[("host", HOST)], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(head.is_empty());

    // Join (wrong code 409, spaced right code 200 + plain cookie, proxied HTTPS __Secure- cookie).
    let join_url = format!("/share/jam/{jam_id}/join?sig={sig}");
    let now_url = format!("/share/jam/{jam_id}/now?sig={sig}");
    let songs_url = format!("/share/jam/{jam_id}/songs?sig={sig}");

    let bad_code = serde_json::to_vec(&json!({"name": "Kim", "code": "000000"})).unwrap();
    let (st, _, body) = c.req("POST", &join_url, &JSON_HDRS, Some(&bad_code)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        json_of(&body)["message"],
        "That code didn't work. Check it with the host."
    );

    let ok_join = serde_json::to_vec(
        &json!({"name": "  Kim\u{200B} ", "code": format!("{} {}", &code[..3], &code[3..])}),
    )
    .unwrap();
    let (st, hdrs, _) = c.req("POST", &join_url, &JSON_HDRS, Some(&ok_join)).await;
    assert_eq!(st, StatusCode::OK);
    let plain = cookie_line(&hdrs, "droppedneedle_jam_guest").expect("plain cookie");
    for part in [
        "HttpOnly",
        "SameSite=Strict",
        &format!("Path=/share/jam/{jam_id}"),
        "Max-Age=604800",
    ] {
        assert!(plain.contains(part), "{plain}");
    }
    assert!(!plain.contains("Secure"));
    let kim_cookie = plain.split(';').next().unwrap().trim().to_owned();

    let ravi = serde_json::to_vec(&json!({"name": "Ravi", "code": code})).unwrap();
    let (st, hdrs, _) = c
        .raw(
            "POST",
            &join_url,
            &[
                ("host", "music.example"),
                ("x-forwarded-proto", "https"),
                ("origin", "https://music.example"),
                ("content-type", "Application/JSON; charset=utf-8"),
            ],
            Some(&ravi),
            Some(SocketAddr::from(([127, 0, 0, 1], 55555))),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let secure = cookie_line(&hdrs, "__Secure-droppedneedle_jam_guest").expect("secure cookie");
    for part in [
        "HttpOnly",
        "SameSite=Strict",
        "Secure",
        &format!("Path=/share/jam/{jam_id}"),
    ] {
        assert!(secure.contains(part), "{secure}");
    }

    // Re-joining while already in makes no new row.
    let people_count = || -> i64 {
        rig.app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM catalog_jam_people WHERE jam_id = ?1",
                [&jam_id],
                |r| r.get(0),
            )
            .unwrap()
    };
    let before_rejoin = people_count();
    let kim_post = [
        ("host", HOST),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
        ("cookie", &kim_cookie),
    ];
    let kim_get = [("host", HOST), ("cookie", kim_cookie.as_str())];
    let kim_del = [
        ("host", HOST),
        ("origin", ORIGIN),
        ("cookie", kim_cookie.as_str()),
    ];
    assert_eq!(
        c.req("POST", &join_url, &kim_post, Some(&ok_join)).await.0,
        StatusCode::OK
    );
    assert_eq!(people_count(), before_rejoin);

    // One refusal table: every refusal is byte-for-byte the same empty 404.
    let bad_sig = "0".repeat(32);
    let bad_page = format!("/share/jam/{jam_id}?sig={bad_sig}");
    let no_sig = format!("/share/jam/{jam_id}");
    let dup_sig = format!("{path}&sig={sig}");
    let bad_song_sig = format!("/share/jam/{jam_id}/songs/nope?sig={bad_sig}");
    let bad_join_sig = format!("/share/jam/{jam_id}/join?sig={bad_sig}");
    let search_q = format!("{songs_url}&q=test");
    let bad_song_ok = format!("/share/jam/{jam_id}/songs/nope?sig={sig}");
    let other_song = format!("/share/jam/{jam_id}/songs/{playing_id}?sig={sig}");
    let suggest_body = serde_json::to_vec(&json!({"track": track_b})).unwrap();
    let huge = vec![b'a'; 4097];
    let xport = [
        ("host", HOST),
        ("origin", "http://music.lan:9999"),
        ("content-type", "application/json"),
    ];
    let xsite = [
        ("host", HOST),
        ("origin", "https://evil.test"),
        ("content-type", "application/json"),
    ];
    let no_origin = [("host", HOST), ("content-type", "application/json")];
    let smuggle = [
        ("host", HOST),
        ("origin", ORIGIN),
        ("content-type", "text/plain; x=application/json"),
    ];
    let kim_xport = [
        ("host", HOST),
        ("origin", "http://music.lan:9999"),
        ("content-type", "application/json"),
        ("cookie", &kim_cookie),
    ];
    let kim_smuggle = [
        ("host", HOST),
        ("origin", ORIGIN),
        ("content-type", "text/plain; x=application/json"),
        ("cookie", &kim_cookie),
    ];
    let kim_del_xport = [
        ("host", HOST),
        ("origin", "http://music.lan:9999"),
        ("cookie", kim_cookie.as_str()),
    ];
    type Refusal<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a [(&'a str, &'a str)],
        Option<&'a [u8]>,
    );
    let empty: &[(&str, &str)] = &[];
    let refusals: [Refusal<'_>; 21] = [
        ("wrong sig", "GET", &bad_page, empty, None),
        ("missing sig", "GET", &no_sig, empty, None),
        ("duplicate sig", "GET", &dup_sig, empty, None),
        ("wrong method + wrong sig", "DELETE", &bad_page, empty, None),
        (
            "wrong method on songs",
            "PUT",
            &songs_url,
            &JSON_HDRS,
            Some(b"{}"),
        ),
        (
            "bad song id + wrong sig",
            "DELETE",
            &bad_song_sig,
            &JSON_HDRS,
            None,
        ),
        (
            "bad body + wrong sig",
            "POST",
            &bad_join_sig,
            &JSON_HDRS,
            Some(b"nope"),
        ),
        ("now without cookie", "GET", &now_url, empty, None),
        ("search without cookie", "GET", &search_q, empty, None),
        (
            "suggest without cookie",
            "POST",
            &songs_url,
            &JSON_HDRS,
            Some(&suggest_body),
        ),
        ("cross-port join", "POST", &join_url, &xport, Some(&ok_join)),
        ("cross-site join", "POST", &join_url, &xsite, Some(&ok_join)),
        (
            "missing origin join",
            "POST",
            &join_url,
            &no_origin,
            Some(&ok_join),
        ),
        (
            "text/plain smuggling join",
            "POST",
            &join_url,
            &smuggle,
            Some(&ok_join),
        ),
        (
            "bad json join",
            "POST",
            &join_url,
            &JSON_HDRS,
            Some(b"{bad"),
        ),
        ("body > 4 KiB", "POST", &join_url, &JSON_HDRS, Some(&huge)),
        (
            "cross-port suggest",
            "POST",
            &songs_url,
            &kim_xport,
            Some(&suggest_body),
        ),
        (
            "text/plain suggest",
            "POST",
            &songs_url,
            &kim_smuggle,
            Some(&suggest_body),
        ),
        (
            "cross-port delete",
            "DELETE",
            &other_song,
            &kim_del_xport,
            None,
        ),
        (
            "bad song id with cookie",
            "DELETE",
            &bad_song_ok,
            &kim_del,
            None,
        ),
        ("someone else's song", "DELETE", &other_song, &kim_del, None),
    ];
    for (why, method, url, hdrs, body) in refusals {
        assert_empty_404(&c.req(method, url, hdrs, body).await, why);
    }

    // 10 refused cross-port posts (past the 8-token write burst) and 22 cross-site
    // joins (past the 20-token stranger burst) must spend zero budget (never 429).
    for _ in 0..10 {
        assert_empty_404(
            &c.req("POST", &songs_url, &kim_xport, Some(&suggest_body))
                .await,
            "cross-port burst spends no budget",
        );
    }
    for _ in 0..22 {
        assert_empty_404(
            &c.req("POST", &join_url, &xsite, Some(&ok_join)).await,
            "cross-site join burst spends no budget",
        );
    }

    // `now`, `now?rev=`, local search, 60 KB search, suggest, take out.
    let (st, _, body) = c.req("GET", &now_url, &kim_get, None).await;
    assert_eq!(st, StatusCode::OK);
    let now_text = String::from_utf8(body).unwrap();
    for hidden in ["Tina Host", "Bob Member", "Ravi"] {
        assert!(!now_text.contains(hidden), "now leaked {hidden}");
    }
    let now_val: Value = serde_json::from_str(&now_text).unwrap();
    assert_eq!(
        (&now_val["status"], &now_val["name"], &now_val["is_playing"]),
        (&json!("in"), &json!("Kim"), &json!(true))
    );
    let rev = now_val["revision"].as_i64().unwrap();
    let (st, _, body) = c
        .req("GET", &format!("{now_url}&rev={rev}"), &kim_get, None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(body.is_empty());

    // Pausing the Jam updates `is_playing` on the guest view.
    for is_playing in [false, true] {
        c.call_ok(
            "PUT",
            "/api/v3/jam/playing",
            &host.authorization,
            Some(json!({
                "player": "host-tab", "song_id": playing_id,
                "position_ms": 0, "is_playing": is_playing,
            })),
        )
        .await;
        let (st, _, body) = c.req("GET", &now_url, &kim_get, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(json_of(&body)["is_playing"], json!(is_playing));
    }

    let q_word = track_b_title
        .split_whitespace()
        .find(|w| w.chars().count() >= 2)
        .unwrap_or(&track_b_title);
    let (st, _, body) = c
        .req("GET", &format!("{songs_url}&q={q_word}"), &kim_get, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        json_of(&body)["songs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == track_b)
    );
    let (st, _, body) = c
        .req(
            "GET",
            &format!("{songs_url}&q={}", "a".repeat(60 * 1024)),
            &kim_get,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_of(&body)["songs"], json!([]));

    let (st, _, body) = c
        .req("POST", &songs_url, &kim_post, Some(&suggest_body))
        .await;
    assert_eq!(st, StatusCode::OK);
    let my_song = json_of(&body)["waiting"][0]["id"].as_i64().unwrap();
    let my_url = format!("/share/jam/{jam_id}/songs/{my_song}?sig={sig}");
    assert_empty_404(
        &c.req("DELETE", &my_url, &kim_del_xport, None).await,
        "cross-port delete own song",
    );
    let (st, _, body) = c.req("DELETE", &my_url, &kim_del, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_of(&body)["waiting"], json!([]));
    assert_eq!(
        c.req("DELETE", &my_url, &kim_del, None).await.0,
        StatusCode::CONFLICT
    );

    // Waiting guest (at the door): sees only waiting, revision, and host_name;
    // search, suggest, and take out all answer empty 404.
    rig.app
        .seed_with(
            "UPDATE catalog_jams SET guest_misses = 100 WHERE id = ?1",
            rusqlite::params![&jam_id],
        )
        .await;
    let waiter_body = serde_json::to_vec(&json!({"name": "Waiter", "code": code})).unwrap();
    let (st, hdrs, body) = c
        .req("POST", &join_url, &JSON_HDRS, Some(&waiter_body))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_of(&body)["status"], "waiting");
    let waiter_cookie = cookie_line(&hdrs, "droppedneedle_jam_guest")
        .expect("waiter cookie")
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_owned();
    let waiter_get = [("host", HOST), ("cookie", waiter_cookie.as_str())];
    let waiter_post = [
        ("host", HOST),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
        ("cookie", waiter_cookie.as_str()),
    ];
    let waiter_del = [
        ("host", HOST),
        ("origin", ORIGIN),
        ("cookie", waiter_cookie.as_str()),
    ];
    let (st, _, body) = c.req("GET", &now_url, &waiter_get, None).await;
    assert_eq!(st, StatusCode::OK);
    let waiter_text = String::from_utf8(body).unwrap();
    for secret in ["Secret Kitchen Jam", "playing", "up_next"] {
        assert!(!waiter_text.contains(secret), "waiting leaked {secret}");
    }
    let waiter_now: Value = serde_json::from_str(&waiter_text).unwrap();
    assert_eq!(
        (&waiter_now["status"], &waiter_now["host_name"]),
        (&json!("waiting"), &json!("Tina Host"))
    );
    assert!(waiter_now["revision"].is_i64());
    assert_empty_404(
        &c.req("GET", &search_q, &waiter_get, None).await,
        "waiting search",
    );
    assert_empty_404(
        &c.req("POST", &songs_url, &waiter_post, Some(&suggest_body))
            .await,
        "waiting suggest",
    );
    assert_empty_404(
        &c.req("DELETE", &other_song, &waiter_del, None).await,
        "waiting take out",
    );

    // Live permission & lifecycle closures (public routes 404; host GET/POST 403; DELETE still works).
    let host_auth = [("authorization", host.authorization.as_str())];
    c.set_download_access(&admin, "admin").await;
    assert_empty_404(
        &c.req("GET", &now_url, &kim_get, None).await,
        "download access narrowed",
    );
    for method in ["GET", "POST"] {
        assert_eq!(
            rig.app
                .call(method, "/api/v3/jam/guests", &host_auth, None)
                .await
                .0,
            StatusCode::FORBIDDEN,
            "narrowed host {method}"
        );
    }
    c.set_download_access(&admin, "everyone").await;

    rig.set_connect_apps(json!({ "shares_enabled": false }))
        .await;
    assert_empty_404(&c.req("GET", &now_url, &kim_get, None).await, "shares off");
    for method in ["GET", "POST"] {
        assert_eq!(
            rig.app
                .call(method, "/api/v3/jam/guests", &host_auth, None)
                .await
                .0,
            StatusCode::FORBIDDEN,
            "shares off host {method}"
        );
    }
    rig.set_connect_apps(json!({ "shares_enabled": true }))
        .await;
    assert_eq!(
        c.req("GET", &now_url, &kim_get, None).await.0,
        StatusCode::OK
    );

    let jam_state = c
        .call_ok("GET", "/api/v3/jam", &host.authorization, None)
        .await;
    let kim_id = jam_state["jam"]["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Kim")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    c.call_ok(
        "DELETE",
        &format!("/api/v3/jam/people/{kim_id}"),
        &host.authorization,
        None,
    )
    .await;
    assert_empty_404(
        &c.req("GET", &now_url, &kim_get, None).await,
        "guest removed",
    );

    c.set_role(&admin, &host.user_id, "user").await;
    assert_empty_404(&c.req("GET", &path, &[], None).await, "host demoted");
    for method in ["GET", "POST"] {
        assert_eq!(
            rig.app
                .call(method, "/api/v3/jam/guests", &host_auth, None)
                .await
                .0,
            StatusCode::FORBIDDEN,
            "demoted host {method}"
        );
    }
    // Demoted host can still turn off the link.
    c.call_ok("DELETE", "/api/v3/jam/guests", &host.authorization, None)
        .await;
    c.set_role(&admin, &host.user_id, "trusted").await;
    assert_empty_404(&c.req("GET", &path, &[], None).await, "link off");

    c.call_ok("POST", "/api/v3/jam/guests", &host.authorization, None)
        .await;
    c.call_ok("DELETE", "/api/v3/jam", &host.authorization, None)
        .await;
    assert_empty_404(&c.req("GET", &path, &[], None).await, "jam ended");

    // Zero DB reads before signature, shares_enabled, origin, and JSON hold:
    // rename `catalog_jams` away; refused requests stay empty 404 and only a
    // valid request reaches the DB and hits the 5xx boundary (carrying headers).
    rig.app
        .seed("ALTER TABLE catalog_jams RENAME TO catalog_jams_gone")
        .await;
    assert_empty_404(
        &c.req("GET", &bad_page, &[], None).await,
        "wrong sig touches no DB",
    );
    assert_empty_404(
        &c.req("POST", &join_url, &xport, Some(&ok_join)).await,
        "cross-port post touches no DB",
    );
    assert_empty_404(
        &c.req("POST", &join_url, &smuggle, Some(&ok_join)).await,
        "text/plain post touches no DB",
    );
    rig.set_connect_apps(json!({ "shares_enabled": false }))
        .await;
    assert_empty_404(
        &c.req("GET", &path, &[], None).await,
        "shares off touches no DB",
    );
    rig.set_connect_apps(json!({ "shares_enabled": true }))
        .await;
    let (st, hdrs, body) = c.req("GET", &path, &[("host", HOST)], None).await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "valid request reaches DB"
    );
    assert!(body.is_empty());
    assert_guest_headers(&hdrs, "live 500 guest headers");

    let err_res = rig.app.state().compat.server_error(
        "/share/jam/x",
        false,
        None,
        StatusCode::SERVICE_UNAVAILABLE,
        Some("5".parse().unwrap()),
    );
    assert_eq!(err_res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_guest_headers(err_res.headers(), "503 guest headers");
    assert_eq!(err_res.headers().get(header::RETRY_AFTER).unwrap(), "5");
    rig.app.stop().await;

    // Base path: cookie Path carries BASE_PATH and page/fonts serve under it.
    let base_app = TestApp::start_configured("jam_guests_base", |mut cfg| {
        cfg.base_path = "/music".to_owned();
        cfg
    })
    .await;
    let bc = Client(&base_app);
    let (_, setup) = base_app
        .call_through_busy("POST", "/music/api/v3/auth/setup", &[], Some(json!({"username": "admin", "password": "admin-password-123", "transport": "bearer"})))
        .await;
    let bearer = format!("Bearer {}", setup["token"].as_str().unwrap());
    base_app
        .seed(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES ('ar-b', 'Artist B', 'artist b', 'person', 0, 0); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) VALUES ('al-b', 'r', 'g', 'Album B', 'album b', 'ar-b', 'manual', 0, 0); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, imported_at, membership_source, availability) \
             VALUES ('tr-b', 'al-b', 'r', '/m/b', 'b.mp3', 'hb', 1, 0, 's', 'Base Song', 'base song', 'Album B', 'album b', 'mp3', 'scan', 0, 'automatic', 'indexed');",
        )
        .await;
    let mut apps_cfg = bc
        .call_ok("GET", "/music/api/v3/settings/connect-apps", &bearer, None)
        .await;
    apps_cfg["shares_enabled"] = json!(true);
    bc.call_ok(
        "PUT",
        "/music/api/v3/settings/connect-apps",
        &bearer,
        Some(apps_cfg),
    )
    .await;
    let jam = bc
        .call_ok("POST", "/music/api/v3/jam", &bearer, Some(json!({"track_ids": ["tr-b"], "player": "base-tab", "position_ms": 0, "is_playing": true})))
        .await;
    let base_jam = jam["id"].as_str().unwrap().to_owned();
    let opened = bc
        .call_ok("POST", "/music/api/v3/jam/guests", &bearer, None)
        .await;
    let base_path = opened["link"]["path"].as_str().unwrap().to_owned();
    let base_code = opened["link"]["code"].as_str().unwrap().to_owned();
    let base_sig = base_path.split_once("?sig=").unwrap().1.to_owned();

    assert_eq!(
        bc.req(
            "GET",
            &format!("/music{base_path}"),
            &[("host", HOST)],
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        bc.req(
            "GET",
            "/music/share/fonts/inter.woff2",
            &[("host", HOST)],
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let body = serde_json::to_vec(&json!({"name": "Sam", "code": base_code})).unwrap();
    let (st, hdrs, _) = bc
        .req(
            "POST",
            &format!("/music/share/jam/{base_jam}/join?sig={base_sig}"),
            &JSON_HDRS,
            Some(&body),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let line = cookie_line(&hdrs, "droppedneedle_jam_guest").expect("base cookie");
    assert!(
        line.contains(&format!("Path=/music/share/jam/{base_jam}")),
        "{line}"
    );
    base_app.stop().await;
}
