//! A person's theme and custom CSS on their account: a change is checked
//! whole and saves all or nothing, the site's switch stops new CSS but not
//! a clear or a switch-off, the browser's copy moves up once, the newest
//! ten saves are kept, an admin's switch-off reaches only its user, and
//! every person learns whether images may load from their outside host.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::TestApp;

const MINE: &str = "/api/v3/me/appearance";
const IMPORT: &str = "/api/v3/me/appearance/import";
const SAVES: &str = "/api/v3/me/appearance/css-saves";
const THEMES: &str = "/api/v3/me/appearance/css-themes";
const SITE: &str = "/api/v3/settings/appearance";

async fn call(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.state().auth.limits.reset();
    app.call(method, uri, &[("authorization", auth)], body)
        .await
}

fn css(text: &str) -> Value {
    json!({ "custom_css": { "text": text } })
}

/// All appearance journeys share one boot using distinct users and explicit
/// site-setting resets between site-mutating phases.
#[tokio::test]
async fn appearance_preferences_css_history_imports_and_admin_controls() {
    let app = TestApp::start("appearance").await;
    let admin = app.login_admin().await;

    phase_album_flames(&app).await;
    phase_saves_keep_newest_ten(&app).await;
    phase_browser_move_writes_once(&app).await;
    phase_admin_turns_off_one_users_css(&app, &admin).await;
    phase_refused_change_saves_nothing(&app, &admin).await;

    // Reset site appearance defaults before sidebar phase.
    let (status, body) = call(
        &app,
        &admin,
        "PUT",
        SITE,
        Some(json!({"site_css": "", "allow_user_css": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    phase_sidebar_expanded(&app, &admin).await;
    phase_css_themes(&app, &admin).await;
    let app = phase_direct_remote_images(app, &admin).await;
    app.stop().await;
}

/// Direct remote images reaches every person through their appearance
/// (on by default, as the refused-change phase reads): off once an admin
/// turns it off, and off while the advanced section cannot be read, since
/// it is a privacy choice.
async fn phase_direct_remote_images(app: TestApp, admin: &str) -> TestApp {
    const ADVANCED: &str = "/api/v3/settings/advanced";
    let member = app.login_user("images-ada").await.authorization;
    let (status, mut advanced) = call(&app, admin, "GET", ADVANCED, None).await;
    assert_eq!(status, StatusCode::OK, "{advanced}");
    advanced["direct_remote_images_enabled"] = json!(false);
    let (status, body) = call(&app, admin, "PUT", ADVANCED, Some(advanced)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&app, &member, "GET", MINE, None).await;
    assert_eq!(body["site"]["direct_remote_images"], json!(false), "{body}");

    // Stored as on, but with a secret that does not open: it reads as off.
    let (app, ()) = app
        .while_stopped(|config| {
            let db = rusqlite::Connection::open(&config.library_db_path).unwrap();
            db.execute(
                "UPDATE config_sections SET value_json = ?1 WHERE key = 'advanced_settings'",
                [r#"{"direct_remote_images_enabled": true, "audiodb_api_key": "v3:bm90LWEtcmVhbC1zZWFs"}"#],
            )
            .unwrap();
        })
        .await;
    let member = app.login_user("images-bob").await.authorization;
    let (status, body) = call(&app, &member, "GET", MINE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["site"]["direct_remote_images"], json!(false), "{body}");
    app
}

/// A refused, oversized or turned-off change saves none of its parts,
/// while clearing the CSS, switching it off and the theme still save with
/// the site's switch off. The site CSS passes the same check.
async fn phase_refused_change_saves_nothing(app: &TestApp, admin: &str) {
    let ada = app.login_user("refused-ada").await.authorization;

    let (status, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stored"], json!(false));
    assert_eq!(body["theme"], Value::Null);
    assert_eq!(
        body["custom_css"],
        json!({"text": "", "enabled": true, "saved_at": null})
    );
    assert_eq!(
        body["site"],
        json!({"css": "", "allow_user_css": true, "direct_remote_images": true})
    );

    let refused = json!({"theme": "dark", "custom_css": {"text": "a {}\nb { c: url(x); }"}});
    let (status, body) = call(app, &ada, "PUT", MINE, Some(refused)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    assert_eq!(
        body["error"]["details"]["problems"],
        json!([{"what": "function:url", "line": 2}])
    );
    let long = json!({"theme": "dark", "custom_css": {"text": "a".repeat(20_001)}});
    let (status, body) = call(app, &ada, "PUT", MINE, Some(long)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TOO_LONG"));
    let (status, body) = call(app, &ada, "PUT", MINE, Some(json!({"theme": null}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a null theme: {body}");
    let (_, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(
        body["stored"],
        json!(false),
        "a refused change saved: {body}"
    );

    let (status, body) = call(app, &ada, "PUT", MINE, Some(css(":root { --x: 1px; }"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["custom_css"]["text"], json!(":root { --x: 1px; }"));
    assert!(body["custom_css"]["saved_at"].is_i64(), "{body}");

    let site = json!({"site_css": "a { b: src(x); }", "allow_user_css": false});
    let (status, body) = call(app, admin, "PUT", SITE, Some(site)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    let site = json!({"site_css": "a".repeat(50_000), "allow_user_css": false});
    let (status, body) = call(app, admin, "PUT", SITE, Some(site)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the site's limit is its own: {body}"
    );
    let site = json!({"site_css": ":root { --site: 1px; }", "allow_user_css": false});
    let (status, body) = call(app, admin, "PUT", SITE, Some(site)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (what, change) in [
        (
            "new text",
            json!({"theme": "light", "custom_css": {"text": "a {}"}}),
        ),
        (
            "switching it on",
            json!({"theme": "light", "custom_css": {"enabled": true}}),
        ),
    ] {
        let (status, body) = call(app, &ada, "PUT", MINE, Some(change)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {body}");
        assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TURNED_OFF"));
    }
    let (_, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(
        body["theme"],
        Value::Null,
        "a turned-off change saved its theme: {body}"
    );
    assert_eq!(
        body["site"],
        json!({
            "css": ":root { --site: 1px; }",
            "allow_user_css": false,
            "direct_remote_images": true
        })
    );

    let off = json!({"theme": "light", "custom_css": {"enabled": false}});
    let (status, body) = call(app, &ada, "PUT", MINE, Some(off)).await;
    assert_eq!(status, StatusCode::OK, "switching off: {body}");
    assert_eq!(body["custom_css"]["enabled"], json!(false));
    let (status, body) = call(app, &ada, "PUT", MINE, Some(css(""))).await;
    assert_eq!(status, StatusCode::OK, "clearing: {body}");
    assert_eq!(body["theme"], json!("light"));
    assert_eq!(body["custom_css"]["text"], json!(""));
}

/// The flames choice starts at all, stays on its account across writes to
/// other appearance fields, and refuses a value outside its three.
async fn phase_album_flames(app: &TestApp) {
    let ada = app.login_user("flames-ada").await.authorization;
    let bob = app.login_user("flames-bob").await.authorization;

    let (_, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(body["track_popularity_flames"], json!("all"));
    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({"track_popularity_flames": "standouts"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["track_popularity_flames"], json!("standouts"));
    let (status, body) = call(app, &ada, "PUT", MINE, Some(json!({"theme": "dark"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["track_popularity_flames"], json!("standouts"));
    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({"track_popularity_flames": "some"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (_, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(body["track_popularity_flames"], json!("standouts"));
    let (_, body) = call(app, &bob, "GET", MINE, None).await;
    assert_eq!(body["track_popularity_flames"], json!("all"));
}

/// The newest ten saves are kept, newest first. Saving the same text again,
/// clearing it and saving only a byte order mark add none, and a clear keeps
/// the history. A sheet of only U+0085 is not blank, so it is kept.
async fn phase_saves_keep_newest_ten(app: &TestApp) {
    let ada = app.login_user("saves-ada").await.authorization;
    for at in 1..=12 {
        let (status, body) =
            call(app, &ada, "PUT", MINE, Some(css(&format!("a{{--n:{at}}}")))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    call(app, &ada, "PUT", MINE, Some(css("a{--n:12}"))).await;
    call(app, &ada, "PUT", MINE, Some(json!({"theme": "dark"}))).await;
    call(app, &ada, "PUT", MINE, Some(css(""))).await;
    let (_, body) = call(app, &ada, "PUT", MINE, Some(css("\u{feff}"))).await;
    assert_eq!(
        body["custom_css"]["text"],
        json!(""),
        "a byte order mark alone is blank: {body}"
    );
    let (status, body) = call(app, &ada, "GET", SAVES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let kept: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|save| save["css"].as_str().unwrap())
        .collect();
    let wanted: Vec<String> = (3..=12).rev().map(|at| format!("a{{--n:{at}}}")).collect();
    assert_eq!(kept, wanted);
    let (_, body) = call(app, &ada, "PUT", MINE, Some(css("\u{85}"))).await;
    assert_eq!(
        body["custom_css"]["text"],
        json!("\u{85}"),
        "a sheet of only U+0085 is kept as text: {body}"
    );
}

/// The move from the browser writes once, while the account holds nothing,
/// and passes the same check.
async fn phase_browser_move_writes_once(app: &TestApp) {
    let ada = app.login_user("import-ada").await.authorization;
    let bob = app.login_user("import-bob").await.authorization;

    let (status, body) = call(
        app,
        &ada,
        "POST",
        IMPORT,
        Some(css("a { b: image-set(x); }")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let first = json!({"theme": "midnight", "custom_css": {"text": "a {}"}});
    let (status, body) = call(app, &ada, "POST", IMPORT, Some(first)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["imported"].clone(), body["stored"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(body["theme"], json!("midnight"));
    let again = json!({"theme": "light", "custom_css": {"text": "b {}"}});
    let (status, body) = call(app, &ada, "POST", IMPORT, Some(again.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], json!(false));
    assert_eq!(body["theme"], json!("midnight"));
    assert_eq!(body["custom_css"]["text"], json!("a {}"));

    call(app, &bob, "PUT", MINE, Some(json!({"theme": "dark"}))).await;
    let (_, body) = call(app, &bob, "POST", IMPORT, Some(again)).await;
    assert_eq!(body["imported"], json!(false), "{body}");
    assert_eq!(body["theme"], json!("dark"));
}

/// An admin's switch-off reaches only its user, keeps their text, and
/// makes no row for a user with none. The summary never holds the text.
async fn phase_admin_turns_off_one_users_css(app: &TestApp, admin: &str) {
    let ada = app.login_user("admin-ada").await;
    let bob = app.login_user("admin-bob").await;
    let cy = app.login_user("admin-cyd").await;
    for who in [&ada, &bob] {
        call(
            app,
            &who.authorization,
            "PUT",
            MINE,
            Some(css("a { color: red; }")),
        )
        .await;
    }
    let summary = |id: &str| format!("/api/v3/admin/users/{id}/custom-css");
    let turn_off = |id: &str| format!("/api/v3/admin/users/{id}/custom-css/turn-off");

    let (status, body) = call(app, admin, "GET", &summary(&bob.user_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["has_css"], json!(true));
    assert_eq!(body["length"], json!(17));
    let mut keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["enabled", "has_css", "length", "saved_at"]);

    let (status, body) = call(app, admin, "POST", &turn_off(&bob.user_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], json!(false));
    let (_, body) = call(app, &bob.authorization, "GET", MINE, None).await;
    assert_eq!(body["custom_css"]["text"], json!("a { color: red; }"));
    assert_eq!(body["custom_css"]["enabled"], json!(false));
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(
        body["custom_css"]["enabled"],
        json!(true),
        "A was turned off: {body}"
    );

    let (status, body) = call(app, admin, "POST", &turn_off(&cy.user_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"has_css": false, "enabled": true, "length": 0, "saved_at": null})
    );
    let (_, body) = call(app, &cy.authorization, "GET", MINE, None).await;
    assert_eq!(body["stored"], json!(false), "a row was made: {body}");

    for (method, uri) in [("GET", summary("nobody")), ("POST", turn_off("nobody"))] {
        let (status, body) = call(app, admin, method, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
    }
}

/// Desktop sidebar expanded state defaults to false, saves via PUT without
/// clobbering theme or custom CSS, still saves when site user CSS is off,
/// rejects null with 400, and saves nothing when paired with refused CSS.
async fn phase_sidebar_expanded(app: &TestApp, admin: &str) {
    let ada = app.login_user("sidebar-ada").await.authorization;

    // Defaults to false before any row exists.
    let (status, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sidebar_expanded"], json!(false));

    // Rejects null with 400 and leaves the account untouched.
    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({"sidebar_expanded": null})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "null sidebar: {body}");

    // Pairing with refused CSS rejects the whole request and saves nothing.
    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({
            "sidebar_expanded": true,
            "custom_css": {"text": "a { b: url(x); }"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    let (_, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(body["stored"], json!(false), "refused change saved: {body}");
    assert_eq!(body["sidebar_expanded"], json!(false));

    // Seed theme and custom CSS, then toggle sidebar_expanded and confirm
    // theme and custom CSS stay intact.
    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({
            "theme": "midnight",
            "custom_css": {"text": ":root { --a: 1px; }"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sidebar_expanded"], json!(false));

    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({"sidebar_expanded": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sidebar_expanded"], json!(true));
    assert_eq!(body["theme"], json!("midnight"));
    assert_eq!(body["custom_css"]["text"], json!(":root { --a: 1px; }"));

    // Updating theme alone keeps sidebar_expanded = true.
    let (status, body) = call(app, &ada, "PUT", MINE, Some(json!({"theme": "light"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sidebar_expanded"], json!(true));
    assert_eq!(body["theme"], json!("light"));

    // Turning off site allow_user_css still allows saving sidebar_expanded,
    // while pairing it with new CSS rejects the whole request and saves nothing.
    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": "", "allow_user_css": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({
            "sidebar_expanded": false,
            "custom_css": {"text": "a {}"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TURNED_OFF"));
    let (_, body) = call(app, &ada, "GET", MINE, None).await;
    assert_eq!(
        body["sidebar_expanded"],
        json!(true),
        "turned-off CSS request still changed sidebar_expanded: {body}"
    );

    let (status, body) = call(
        app,
        &ada,
        "PUT",
        MINE,
        Some(json!({"sidebar_expanded": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sidebar_expanded"], json!(false));
    assert_eq!(body["theme"], json!("light"));
    assert_eq!(body["custom_css"]["text"], json!(":root { --a: 1px; }"));
}

/// A person's named CSS themes: own-only snapshots with folded-name
/// uniqueness, a cap, revision and hash on CSS change only, no-op updates
/// that write nothing, apply through the person's appearance alone, the
/// site switch matrix, re-checks at apply, and delete preserving the
/// current appearance and its saves.
async fn phase_css_themes(app: &TestApp, admin: &str) {
    const CSS_X: &str = ":root { --x: 1px; }";
    const CSS_X_HASH: &str = "136f5a2da14493930caa24546a37030379a5543a8d417f5f3592fc8e319ff90a";
    const CSS_Y: &str = ":root { --y: 2px; }";
    const CSS_Y_HASH: &str = "4d8c6f5c70719a045d9f7c77ae40a1809a02ca18e3947e7faf538e19ed72bf24";
    const CSS_BLUE: &str = "b { color: blue; }";
    const CSS_BLUE_HASH: &str = "00946597f698bfcef2c553a0c9cbcce1f759ff84c8b4f812a7a738f5398c4190";
    const SITE_CSS: &str = ":root { --site: 1px; }";

    let theme_path = |id: &str| format!("{THEMES}/{id}");
    let names = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|theme| theme["name"].as_str().unwrap().to_owned())
            .collect()
    };

    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let ada = app.login_user("themes-ada").await;
    let bob = app.login_user("themes-bob").await;

    let (status, body) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    for bad_name in ["", "   ", &"a".repeat(65), "bad\tname", "bad\u{7}name"] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "POST",
            THEMES,
            Some(json!({"name": bad_name, "css": CSS_X})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_name:?}: {body}");
        assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_INVALID"));
    }
    for empty_css in ["", "  \n"] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "POST",
            THEMES,
            Some(json!({"name": "Empty", "css": empty_css})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{empty_css:?}: {body}");
        assert_eq!(body["error"]["code"], json!("CSS_THEME_EMPTY"));
    }
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Refused", "css": "a { b: url(x); }"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    assert_eq!(
        body["error"]["details"]["problems"],
        json!([{"what": "function:url", "line": 1}])
    );
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Backslash", "css": "a { b: c\\d; }"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Long", "css": "a".repeat(20_001)})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TOO_LONG"));
    let (_, body) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(body, json!([]), "a refused create wrote a theme: {body}");

    let (status, cafe) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "  Café  ", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cafe}");
    assert_eq!(cafe["name"], json!("Café"), "the name is trimmed: {cafe}");
    assert_eq!(cafe["css"], json!(CSS_X));
    assert_eq!(cafe["revision"], json!(1));
    assert_eq!(cafe["content_hash"], json!(CSS_X_HASH));
    assert_eq!(cafe["created_at"], cafe["updated_at"], "{cafe}");
    assert!(
        cafe["created_at"].as_i64().is_some_and(|at| at > 0),
        "{cafe}"
    );
    let cafe_id = cafe["id"].as_str().unwrap().to_owned();
    assert!(!cafe_id.is_empty(), "{cafe}");

    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "  CAFE  ", "css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_TAKEN"));

    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Café", "css": CSS_X})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "another person may reuse it: {body}"
    );

    let (status, body) = call(app, &bob.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(
        app,
        &bob.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "Stolen"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NOT_FOUND"));
    let (status, body) = call(
        app,
        &bob.authorization,
        "DELETE",
        &theme_path(&cafe_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NOT_FOUND"));
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/apply", theme_path(&cafe_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NOT_FOUND"));
    let unknown = "00000000-0000-0000-0000-000000000000";
    for (method, uri, payload) in [
        ("GET", theme_path(unknown), None),
        ("PUT", theme_path(unknown), Some(json!({"name": "X"}))),
        ("DELETE", theme_path(unknown), None),
        ("POST", format!("{}/apply", theme_path(unknown)), None),
    ] {
        let (status, body) = call(app, &ada.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        assert_eq!(body["error"]["code"], json!("CSS_THEME_NOT_FOUND"));
    }

    for (name, css_text) in [("alpha", "a { color: red; }"), ("Zulu", CSS_Y)] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "POST",
            THEMES,
            Some(json!({"name": name, "css": css_text})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let (status, body) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(names(&body), ["alpha", "Café", "Zulu"], "{body}");
    for summary in body.as_array().unwrap() {
        let mut keys: Vec<&String> = summary.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["id", "length", "name", "revision", "updated_at"],
            "a summary hides the sheet: {summary}"
        );
    }
    let cafe_summary = &body.as_array().unwrap()[1];
    assert_eq!(cafe_summary["length"], json!(19), "{cafe_summary}");
    assert_eq!(cafe_summary["revision"], json!(1));
    let (_, body) = call(app, &bob.authorization, "GET", THEMES, None).await;
    assert_eq!(names(&body), ["Café"], "{body}");

    let (status, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "content_hash",
            "created_at",
            "css",
            "id",
            "name",
            "revision",
            "updated_at"
        ],
        "{body}"
    );
    assert_eq!(body, cafe, "the read is the created theme: {body}");

    let sixty_four = "a".repeat(64);
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": sixty_four, "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "64 chars is allowed: {body}");
    assert_eq!(body["name"], json!(sixty_four));
    let long_id = body["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        app,
        &ada.authorization,
        "DELETE",
        &theme_path(&long_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"success": true}));

    for noop in [
        json!({"name": " Café ", "css": CSS_X}),
        json!({}),
        json!({"name": "Café"}),
        json!({"css": CSS_X}),
    ] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path(&cafe_id),
            Some(noop.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{noop}: {body}");
        assert_eq!(body, cafe, "a no-op update wrote: {noop}");
    }
    for null_field in [json!({"name": null}), json!({"css": null})] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path(&cafe_id),
            Some(null_field.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{null_field}: {body}");
    }

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "ALPHA"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_TAKEN"));
    let (_, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(body, cafe, "a refused rename changed it: {body}");

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "  Café Noir "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], json!("Café Noir"));
    assert_eq!(body["css"], json!(CSS_X));
    assert_eq!(body["revision"], json!(1), "a rename keeps the revision");
    assert_eq!(body["content_hash"], json!(CSS_X_HASH));
    assert!(
        body["updated_at"].as_i64().unwrap() >= cafe["updated_at"].as_i64().unwrap(),
        "{body}"
    );

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "café noir"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "own folded name may change case: {body}"
    );
    assert_eq!(body["name"], json!("café noir"));
    assert_eq!(body["revision"], json!(1));
    assert_eq!(body["content_hash"], json!(CSS_X_HASH));

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], json!(2), "new CSS bumps the revision");
    assert_eq!(body["content_hash"], json!(CSS_Y_HASH));
    assert_eq!(body["name"], json!("café noir"));
    let after_css_change = body["updated_at"].as_i64().unwrap();

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], json!(2));
    assert_eq!(
        body["updated_at"].as_i64().unwrap(),
        after_css_change,
        "the same CSS again writes nothing: {body}"
    );

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "Styles", "css": CSS_BLUE})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], json!("Styles"));
    assert_eq!(body["revision"], json!(3));
    assert_eq!(body["content_hash"], json!(CSS_BLUE_HASH));
    let styled = body.clone();

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "Nope", "css": "a { b: url(x); }"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    let (_, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(body, styled, "a refused update changed part of it: {body}");

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"css": "  "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_EMPTY"));
    let (_, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(body, styled, "an empty update changed it: {body}");

    let cap = app.login_user("themes-cap").await.authorization;
    let mut cap_ids = Vec::new();
    for at in 1..=50 {
        let (status, body) = call(
            app,
            &cap,
            "POST",
            THEMES,
            Some(json!({"name": format!("Theme {at:02}"), "css": "a { color: red; }"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "theme {at}: {body}");
        cap_ids.push(body["id"].as_str().unwrap().to_owned());
    }
    let (status, body) = call(
        app,
        &cap,
        "POST",
        THEMES,
        Some(json!({"name": "Theme 51", "css": "a { color: red; }"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_LIMIT_REACHED"));
    let (_, body) = call(app, &cap, "GET", THEMES, None).await;
    assert_eq!(body.as_array().unwrap().len(), 50, "{body}");
    let (status, body) = call(
        app,
        &cap,
        "PUT",
        &theme_path(&cap_ids[0]),
        Some(json!({"name": "Theme One Renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a rename at the cap: {body}");
    let (status, body) = call(
        app,
        &cap,
        "PUT",
        &theme_path(&cap_ids[1]),
        Some(json!({"css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "an update at the cap: {body}");
    assert_eq!(body["revision"], json!(2));
    let (status, body) = call(
        app,
        &cap,
        "POST",
        &format!("{}/apply", theme_path(&cap_ids[2])),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "an apply at the cap: {body}");
    assert_eq!(body["custom_css"]["text"], json!("a { color: red; }"));

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        MINE,
        Some(json!({
            "theme": "midnight",
            "sidebar_expanded": true,
            "track_popularity_flames": "off",
            "custom_css": {"text": "old { color: black; }", "enabled": true}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, saves_before) = call(app, &ada.authorization, "GET", SAVES, None).await;
    let (_, theme_before) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;

    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        &format!("{}/apply", theme_path(&cafe_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["custom_css"]["text"], json!(CSS_BLUE), "{body}");
    assert_eq!(body["custom_css"]["enabled"], json!(true));
    assert!(body["custom_css"]["saved_at"].is_i64(), "{body}");
    let applied_saved_at = body["custom_css"]["saved_at"].clone();
    assert_eq!(
        body["theme"],
        json!("midnight"),
        "apply keeps the theme: {body}"
    );
    assert_eq!(body["sidebar_expanded"], json!(true), "{body}");
    assert_eq!(body["track_popularity_flames"], json!("off"), "{body}");
    assert_eq!(
        body["site"]["css"],
        json!(SITE_CSS),
        "site CSS untouched: {body}"
    );
    assert_eq!(body["site"]["allow_user_css"], json!(true));

    let (_, theme_after) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(theme_after, theme_before, "apply changed the theme row");
    let (_, saves_after) = call(app, &ada.authorization, "GET", SAVES, None).await;
    assert_eq!(
        saves_after.as_array().unwrap()[0]["css"],
        json!(CSS_BLUE),
        "{saves_after}"
    );
    assert_eq!(
        saves_after.as_array().unwrap().len(),
        saves_before.as_array().unwrap().len() + 1,
        "apply keeps the usual save history: {saves_after}"
    );

    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        &format!("{}/apply", theme_path(&cafe_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["custom_css"]["saved_at"], applied_saved_at, "{body}");
    let (_, saves_again) = call(app, &ada.authorization, "GET", SAVES, None).await;
    assert_eq!(
        saves_again, saves_after,
        "re-applying the same CSS adds no save"
    );

    app.seed_with(
        "INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, \
         content_hash, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 1, 'seeded', 1, 1)",
        rusqlite::params![
            "seeded-bad",
            ada.user_id,
            "Seeded Bad",
            "seeded bad",
            "a { b: url(x); }"
        ],
    )
    .await;
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        &format!("{}/apply", theme_path("seeded-bad")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_REFUSED"));
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(
        body["custom_css"]["text"],
        json!(CSS_BLUE),
        "a refused apply changed it: {body}"
    );

    app.seed_with(
        "INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, \
         content_hash, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 1, 'seeded', 1, 1)",
        rusqlite::params![
            "seeded-long",
            ada.user_id,
            "Seeded Long",
            "seeded long",
            "a".repeat(20_001)
        ],
    )
    .await;
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        &format!("{}/apply", theme_path("seeded-long")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TOO_LONG"));
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(body["custom_css"]["text"], json!(CSS_BLUE), "{body}");

    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "reads stay allowed: {body}");
    assert!(names(&body).iter().any(|name| name == "Styles"), "{body}");
    let (status, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "Styles Off"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a name-only rename stays allowed: {body}"
    );
    assert_eq!(body["name"], json!("Styles Off"));
    for (what, method, uri, payload) in [
        (
            "create",
            "POST",
            THEMES.to_owned(),
            Some(json!({"name": "New", "css": CSS_X})),
        ),
        (
            "update with CSS",
            "PUT",
            theme_path(&cafe_id),
            Some(json!({"css": CSS_Y})),
        ),
        (
            "update carrying the same CSS",
            "PUT",
            theme_path(&cafe_id),
            Some(json!({"css": CSS_BLUE})),
        ),
        (
            "apply",
            "POST",
            format!("{}/apply", theme_path(&cafe_id)),
            None,
        ),
    ] {
        let (status, body) = call(app, &ada.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {body}");
        assert_eq!(
            body["error"]["code"],
            json!("CUSTOM_CSS_TURNED_OFF"),
            "{what}"
        );
    }
    let (_, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(body["name"], json!("Styles Off"), "{body}");
    assert_eq!(body["css"], json!(CSS_BLUE), "{body}");
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(body["custom_css"]["text"], json!(CSS_BLUE), "{body}");
    assert_eq!(body["custom_css"]["enabled"], json!(true), "{body}");

    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _) = call(
        app,
        &ada.authorization,
        "POST",
        &format!("{}/apply", theme_path(&cafe_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, appearance_before) = call(app, &ada.authorization, "GET", MINE, None).await;
    let (_, saves_before) = call(app, &ada.authorization, "GET", SAVES, None).await;
    let (status, body) = call(
        app,
        &ada.authorization,
        "DELETE",
        &theme_path(&cafe_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"success": true}));
    let (status, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NOT_FOUND"));
    let (_, body) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert!(
        !names(&body).iter().any(|name| name == "Styles Off"),
        "{body}"
    );
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(
        body, appearance_before,
        "delete changed the appearance: {body}"
    );
    let (_, body) = call(app, &ada.authorization, "GET", SAVES, None).await;
    assert_eq!(body, saves_before, "delete changed the saves: {body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "DELETE",
        &theme_path(&cafe_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": "", "allow_user_css": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "site reset: {body}");
}
