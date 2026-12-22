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
const THEME_IMPORT: &str = "/api/v3/me/appearance/css-themes/import";
const SHARED_THEMES: &str = "/api/v3/me/appearance/shared-css-themes";
const ADMIN_THEMES: &str = "/api/v3/admin/css-themes";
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
    phase_css_theme_sharing(&app, &admin).await;
    phase_css_theme_packages(&app, &admin).await;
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

/// A person's named CSS themes: validation, folded-name uniqueness, cap,
/// revision/hash updates, no-op PUT, apply isolation, `allow_user_css` matrix,
/// and delete preserving current appearance and saves.
async fn phase_css_themes(app: &TestApp, admin: &str) {
    const CSS_X: &str = ":root { --x: 1px; }";
    const CSS_Y: &str = ":root { --y: 2px; }";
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

    for bad_name in ["", "   ", "\u{0301}", &"a".repeat(65), "bad\tname"] {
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
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Empty", "css": "  \n"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_EMPTY"));

    let (status, cafe) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "  Café  ", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cafe}");
    assert_eq!(cafe["name"], json!("Café"));
    assert_eq!(cafe["css"], json!(CSS_X));
    assert_eq!(cafe["revision"], json!(1));
    let hash_x = cafe["content_hash"].as_str().unwrap().to_owned();
    assert_eq!(hash_x.len(), 64, "{cafe}");
    let cafe_id = cafe["id"].as_str().unwrap().to_owned();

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

    // Another person may reuse the same folded name.
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Café", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "alpha", "css": "a { color: red; }"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alpha_id = body["id"].as_str().unwrap().to_owned();

    // Summary list is sorted by folded name and omits CSS text; GET returns full theme.
    let (status, list) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["alpha", "Café"]);
    assert!(list[1].get("css").is_none(), "{list}");
    assert_eq!(list[1]["length"], json!(CSS_X.len()));

    let (status, full) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    assert_eq!(full, cafe);

    // No-op PUT writes nothing; rename keeps revision and hash; CSS update bumps both.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": " Café ", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, cafe);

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

    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "café noir"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], json!("café noir"));
    assert_eq!(body["revision"], json!(1));
    assert_eq!(body["content_hash"], json!(hash_x));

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
    assert_ne!(body["content_hash"], json!(hash_x));
    assert_eq!(body["content_hash"].as_str().unwrap().len(), 64);

    // 50-theme cap: seed 49 rows directly, add the 50th, refuse the 51st.
    let cap_user = app.login_user("themes-cap").await;
    app.seed_with(
        "WITH RECURSIVE cnt(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM cnt WHERE n < 49) \
         INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, \
         content_hash, created_at, updated_at) \
         SELECT 'cap-' || n, ?, 'Theme ' || n, 'theme ' || n, ':root { --c: 1px; }', \
         1, 'seeded', 1, 1 FROM cnt",
        rusqlite::params![cap_user.user_id],
    )
    .await;
    let (status, body) = call(
        app,
        &cap_user.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Theme 50", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        &cap_user.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Theme 51", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_LIMIT_REACHED"));

    // Apply snapshots into custom_css, turns it on, records save history, and keeps other fields.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        MINE,
        Some(json!({
            "theme": "midnight",
            "sidebar_expanded": true,
            "track_popularity_flames": "off",
            "custom_css": {"text": "old { color: black; }", "enabled": false}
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
    assert_eq!(body["custom_css"]["text"], json!(CSS_Y));
    assert_eq!(body["custom_css"]["enabled"], json!(true));
    assert_eq!(body["theme"], json!("midnight"));
    assert_eq!(body["sidebar_expanded"], json!(true));
    assert_eq!(body["track_popularity_flames"], json!("off"));
    assert_eq!(body["site"]["css"], json!(SITE_CSS));

    let (_, theme_after) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(theme_after, theme_before);
    let (_, saves_after) = call(app, &ada.authorization, "GET", SAVES, None).await;
    assert_eq!(saves_after.as_array().unwrap()[0]["css"], json!(CSS_Y));
    assert_eq!(
        saves_after.as_array().unwrap().len(),
        saves_before.as_array().unwrap().len() + 1
    );

    // Seeded invalid sheet is refused on apply without changing the active CSS.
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
    assert_eq!(body["custom_css"]["text"], json!(CSS_Y));

    // allow_user_css: false allows list/rename/delete and refuses create/CSS-update/apply with 403
    // even before CSS lint.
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
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&cafe_id),
        Some(json!({"name": "Styles Off"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (method, uri, payload) in [
        (
            "POST",
            THEMES.to_owned(),
            Some(json!({"name": "New", "css": "a { b: url(x); }"})),
        ),
        (
            "PUT",
            theme_path(&cafe_id),
            Some(json!({"css": "a { b: url(x); }"})),
        ),
        ("POST", format!("{}/apply", theme_path(&cafe_id)), None),
    ] {
        let (status, body) = call(app, &ada.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
        assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TURNED_OFF"));
    }

    // Delete stays allowed while off and preserves current appearance and save history.
    let (_, appearance_before) = call(app, &ada.authorization, "GET", MINE, None).await;
    let (_, saves_before) = call(app, &ada.authorization, "GET", SAVES, None).await;
    let (status, body) = call(
        app,
        &ada.authorization,
        "DELETE",
        &theme_path(&alpha_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "DELETE",
        &theme_path(&cafe_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(app, &ada.authorization, "GET", &theme_path(&cafe_id), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NOT_FOUND"));
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(body, appearance_before);
    let (_, body) = call(app, &ada.authorization, "GET", SAVES, None).await;
    assert_eq!(body, saves_before);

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

/// Portable theme packages: a valid schema-v1 package imports as a new
/// private local theme through the usual create rules; a bad version, id,
/// revision or hash is refused before anything is written, and no import
/// mutates an existing theme, the caller's appearance, saves or site CSS.
async fn phase_css_theme_packages(app: &TestApp, admin: &str) {
    const CSS_X: &str = ":root { --x: 1px; }";
    const CSS_Y: &str = ":root { --y: 2px; }";
    const PKG_CSS: &str = "[data-part=\"shell\"] { --x: 1px; }";
    const SITE_CSS: &str = ":root { --site: 1px; }";

    fn sha256_hex(css: &str) -> String {
        use sha2::Digest as _;
        hex::encode(sha2::Sha256::digest(css.as_bytes()))
    }

    let theme_path = |id: &str| format!("{THEMES}/{id}");
    let admin_path = |id: &str| format!("{ADMIN_THEMES}/{id}");
    let make_package = |id: &str, revision: i64, name: &str, css: &str| -> Value {
        json!({
            "schema_version": 1,
            "id": id,
            "revision": revision,
            "content_hash": sha256_hex(css),
            "name": name,
            "css": css,
        })
    };
    let theme_count = |list: &Value| list.as_array().unwrap().len();

    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let ada = app.login_user("pkg-ada").await;
    let bob = app.login_user("pkg-bob").await;

    let (status, original) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Original", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{original}");
    let original_id = original["id"].as_str().unwrap().to_owned();
    let (_, original_before) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&original_id),
        None,
    )
    .await;
    let (_, appearance_before) = call(app, &ada.authorization, "GET", MINE, None).await;
    let (_, saves_before) = call(app, &ada.authorization, "GET", SAVES, None).await;

    // A valid package imports as a new private local theme: a fresh id,
    // revision 1 and the server-computed hash; the package id is never
    // reused as a local id.
    let package = make_package("pkg-theme-001", 3, "Package Theme", PKG_CSS);
    let (status, imported) = call(
        app,
        &ada.authorization,
        "POST",
        THEME_IMPORT,
        Some(package.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_ne!(imported["id"], json!("pkg-theme-001"), "{imported}");
    assert_eq!(imported["revision"], json!(1), "{imported}");
    assert_eq!(imported["visibility"], json!("private"), "{imported}");
    assert_eq!(imported["disabled"], json!(false), "{imported}");
    assert_eq!(imported["name"], json!("Package Theme"), "{imported}");
    assert_eq!(imported["css"], json!(PKG_CSS), "{imported}");
    assert_eq!(
        imported["content_hash"],
        json!(sha256_hex(PKG_CSS)),
        "{imported}"
    );
    let imported_id = imported["id"].as_str().unwrap().to_owned();

    // Unauthenticated import answers 401 from the session gate.
    let (status, body) = app
        .call("POST", THEME_IMPORT, &[], Some(package.clone()))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // The same package again under the same folded name is taken; under a
    // new name it imports as another distinct local theme.
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEME_IMPORT,
        Some(package.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_TAKEN"));
    let mut renamed = package.clone();
    renamed["name"] = json!("Package Theme Copy");
    let (status, copy) = call(app, &ada.authorization, "POST", THEME_IMPORT, Some(renamed)).await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    assert_ne!(copy["id"], json!(imported_id), "{copy}");
    assert_eq!(copy["revision"], json!(1), "{copy}");
    assert_eq!(copy["visibility"], json!("private"), "{copy}");

    // Unknown extra fields are ignored: they are not stored, and a stray
    // visibility/disabled in a package never takes effect.
    let mut extras = make_package("pkg-extras", 1, "Extras Theme", CSS_Y);
    extras["description"] = json!("x");
    extras["tags"] = json!(["a"]);
    extras["author_display"] = json!("someone");
    extras["source"] = json!("test");
    extras["visibility"] = json!("shared");
    extras["disabled"] = json!(true);
    let (status, body) = call(app, &ada.authorization, "POST", THEME_IMPORT, Some(extras)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], json!("private"), "{body}");
    assert_eq!(body["disabled"], json!(false), "{body}");
    assert!(body.get("description").is_none(), "{body}");
    assert!(body.get("tags").is_none(), "{body}");

    let (_, list) = call(app, &ada.authorization, "GET", THEMES, None).await;
    let stable_count = theme_count(&list);

    // Bad version, blank id, low revision and bad or mismatched hashes are
    // package-invalid; nothing is written for any of them.
    let mut bad_version = package.clone();
    bad_version["schema_version"] = json!(2);
    let mut blank_id = package.clone();
    blank_id["id"] = json!(" ");
    let mut bad_revision = package.clone();
    bad_revision["revision"] = json!(0);
    let mut malformed_hash = package.clone();
    malformed_hash["content_hash"] = json!("not-a-sha256");
    let upper_hash = sha256_hex(PKG_CSS).to_uppercase();
    assert_ne!(upper_hash, sha256_hex(PKG_CSS));
    let mut uppercase_hash = package.clone();
    uppercase_hash["content_hash"] = json!(upper_hash);
    let mut tampered = package.clone();
    tampered["css"] = json!(":root { --tampered: 1px; }");
    for bad in [
        bad_version,
        blank_id,
        bad_revision,
        malformed_hash,
        uppercase_hash,
        tampered,
    ] {
        let (status, body) = call(app, &ada.authorization, "POST", THEME_IMPORT, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], json!("CSS_THEME_PACKAGE_INVALID"));
    }
    let mut missing_css = package.clone();
    missing_css.as_object_mut().unwrap().remove("css").unwrap();
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEME_IMPORT,
        Some(missing_css),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("INVALID_INPUT"));
    let (_, list) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(theme_count(&list), stable_count, "{list}");

    // With the package itself sound, the usual create rules answer: empty,
    // refused and over-limit sheets, and invalid names.
    let long_css = format!("/*{}*/ :root {{ --x: 1px; }}", "a".repeat(20_001));
    for (bad, code) in [
        (
            make_package("pkg-empty", 1, "Empty Pkg", ""),
            "CSS_THEME_EMPTY",
        ),
        (
            make_package(
                "pkg-refused",
                1,
                "Refused Pkg",
                "body { background: url(https://example.invalid/x.png); }",
            ),
            "CUSTOM_CSS_REFUSED",
        ),
        (
            make_package("pkg-long", 1, "Long Pkg", &long_css),
            "CUSTOM_CSS_TOO_LONG",
        ),
        (
            make_package("pkg-badname", 1, "bad\tname", CSS_X),
            "CSS_THEME_NAME_INVALID",
        ),
        (
            make_package("pkg-longname", 1, &"a".repeat(65), CSS_X),
            "CSS_THEME_NAME_INVALID",
        ),
    ] {
        let (status, body) = call(app, &ada.authorization, "POST", THEME_IMPORT, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], json!(code), "{body}");
    }
    let (_, list) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(theme_count(&list), stable_count, "{list}");

    // A folded-name collision with an existing theme is taken.
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Café", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let folded = make_package("pkg-folded", 1, "CAFE", CSS_Y);
    let (status, body) = call(app, &ada.authorization, "POST", THEME_IMPORT, Some(folded)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_TAKEN"));

    // The 50-theme cap refuses an import too.
    let cap_user = app.login_user("pkg-cap").await;
    app.seed_with(
        "WITH RECURSIVE cnt(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM cnt WHERE n < 50) \
         INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, content_hash, created_at, updated_at) \
         SELECT 'pkg-cap-' || n, ?, 'Cap ' || n, 'cap ' || n, ':root { --c: 1px; }', 1, 'seeded', 1, 1 FROM cnt",
        rusqlite::params![cap_user.user_id],
    )
    .await;
    let capped = make_package("pkg-capped", 1, "Capped Import", CSS_X);
    let (status, body) = call(
        app,
        &cap_user.authorization,
        "POST",
        THEME_IMPORT,
        Some(capped),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_LIMIT_REACHED"));

    // An own shared, admin-disabled theme still reads in full for its
    // owner, so its export package fields are all present; importing that
    // package elsewhere lands a new private copy.
    let (status, exportable) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Exportable", "css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exportable}");
    let exportable_id = exportable["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&exportable_id),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        admin,
        "POST",
        &format!("{}/disable", admin_path(&exportable_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["disabled"], json!(true), "{body}");
    let (status, detail) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&exportable_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["visibility"], json!("shared"), "{detail}");
    assert_eq!(detail["disabled"], json!(true), "{detail}");
    for field in ["id", "revision", "content_hash", "name", "css"] {
        assert!(detail.get(field).is_some(), "{field} missing: {detail}");
    }
    let exported = json!({
        "schema_version": 1,
        "id": detail["id"],
        "revision": detail["revision"],
        "content_hash": detail["content_hash"],
        "name": "Exported Copy",
        "css": detail["css"],
    });
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        THEME_IMPORT,
        Some(exported),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_ne!(body["id"], detail["id"], "{body}");
    assert_eq!(body["revision"], json!(1), "{body}");
    assert_eq!(body["visibility"], json!("private"), "{body}");
    assert_eq!(body["disabled"], json!(false), "{body}");
    assert_eq!(body["name"], json!("Exported Copy"), "{body}");
    assert_eq!(body["css"], json!(CSS_Y), "{body}");

    // While people's own CSS is off, import is refused but reads still work.
    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let turned_off = make_package("pkg-off", 1, "Turned Off Import", CSS_X);
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        THEME_IMPORT,
        Some(turned_off),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TURNED_OFF"));
    let (status, body) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&imported_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // No import wrote an existing theme, the caller's appearance or saves,
    // or the site CSS.
    let (_, body) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&original_id),
        None,
    )
    .await;
    assert_eq!(body, original_before);
    let (_, body) = call(app, &ada.authorization, "GET", MINE, None).await;
    assert_eq!(
        body["custom_css"], appearance_before["custom_css"],
        "{body}"
    );
    assert_eq!(body["site"], appearance_before["site"], "{body}");
    let (_, body) = call(app, &ada.authorization, "GET", SAVES, None).await;
    assert_eq!(body, saves_before);
}

/// Shared themes: visibility, display-name privacy (`shown_name!`), apply,
/// fork (name rules and cap), admin moderation (list, review, disable,
/// re-enable, delete), `read_only` API key denial, and `allow_user_css: false`.
async fn phase_css_theme_sharing(app: &TestApp, admin: &str) {
    const CSS_X: &str = ":root { --x: 1px; }";
    const CSS_Y: &str = ":root { --y: 2px; }";
    const SITE_CSS: &str = ":root { --site: 1px; }";

    let theme_path = |id: &str| format!("{THEMES}/{id}");
    let shared_path = |id: &str| format!("{SHARED_THEMES}/{id}");
    let admin_path = |id: &str| format!("{ADMIN_THEMES}/{id}");
    let names = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|theme| theme["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let not_found = |body: &Value| {
        assert_eq!(
            body["error"]["code"],
            json!("CSS_THEME_NOT_FOUND"),
            "{body}"
        );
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

    let ada = app.login_user("share-ada").await;
    let bob = app.login_user("share-bob").await;
    let cara = app.login_user("share-cara").await;
    app.seed_with(
        "UPDATE auth_users SET display_name = 'Cara D', display_name_chosen = 1 WHERE id = ?",
        rusqlite::params![cara.user_id],
    )
    .await;
    let (status, ro_key) = call(
        app,
        admin,
        "POST",
        "/api/v3/admin/api-keys",
        Some(json!({"name": "ro-css", "scope": "read_only", "expiry": "never"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ro_key}");
    let ro_auth = format!("Bearer {}", ro_key["token"].as_str().unwrap());

    let create = |auth: &str, name: &str, css: &str| {
        let auth = auth.to_owned();
        let name = name.to_owned();
        let css = css.to_owned();
        async move {
            let (status, body) = call(
                app,
                &auth,
                "POST",
                THEMES,
                Some(json!({"name": name, "css": css})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
    };
    let created = create(&ada.authorization, "Shared One", CSS_X).await;
    assert_eq!(created["visibility"], json!("private"));
    assert_eq!(created["disabled"], json!(false));
    let created_id = created["id"].as_str().unwrap().to_owned();
    let hash_x = created["content_hash"].as_str().unwrap().to_owned();
    let secret_id = create(&ada.authorization, "Secret Drawer", CSS_Y).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cara_id = create(&cara.authorization, "Cara Share", CSS_Y).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seeded timestamp distinguishes real writes from no-op updates.
    app.seed_with(
        "INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, \
         content_hash, created_at, updated_at) VALUES (?, ?, 'Seed Shared', 'seed shared', ?, 1, 'seeded', 1000, 1000)",
        rusqlite::params![ "seed-shared", ada.user_id, CSS_X ],
    )
    .await;

    // Private isolation: lists are empty and non-owner paths return 404.
    assert_eq!(
        call(app, &bob.authorization, "GET", SHARED_THEMES, None)
            .await
            .1,
        json!([])
    );
    assert_eq!(
        call(app, admin, "GET", ADMIN_THEMES, None).await.1,
        json!([])
    );
    for (auth, method, uri, payload) in [
        (
            &bob.authorization,
            "POST",
            format!("{}/apply", shared_path(&created_id)),
            None,
        ),
        (
            &bob.authorization,
            "POST",
            format!("{}/fork", shared_path(&created_id)),
            Some(json!({})),
        ),
        (
            &bob.authorization,
            "PUT",
            theme_path(&created_id),
            Some(json!({"visibility": "shared"})),
        ),
        (&bob.authorization, "GET", theme_path(&created_id), None),
        (&bob.authorization, "DELETE", theme_path(&created_id), None),
    ] {
        let (status, body) = call(app, auth, method, &uri, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        not_found(&body);
    }
    for (method, uri) in [
        ("GET", admin_path(&secret_id)),
        ("POST", format!("{}/disable", admin_path(&secret_id))),
        ("POST", format!("{}/enable", admin_path(&secret_id))),
        ("DELETE", admin_path(&secret_id)),
        ("GET", admin_path("missing-theme")),
    ] {
        let (status, body) = call(app, admin, method, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        not_found(&body);
    }

    // Share/unshare bumps updated_at only on real change; revision and hash stay.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], json!(1));
    assert_eq!(body["content_hash"], json!("seeded"));
    let shared_at = body["updated_at"].as_i64().unwrap();
    assert!(shared_at > 1000, "{body}");
    let (_, noop) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(noop["updated_at"], json!(shared_at), "no-op wrote: {noop}");
    assert_eq!(
        call(app, &ada.authorization, "GET", SHARED_THEMES, None)
            .await
            .1,
        json!([])
    );
    assert_eq!(
        call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path("seed-shared"),
            Some(json!({"visibility": "private"}))
        )
        .await
        .1["visibility"],
        json!("private")
    );
    assert_eq!(
        call(app, &bob.authorization, "GET", SHARED_THEMES, None)
            .await
            .1,
        json!([])
    );
    for (auth, id) in [
        (&ada.authorization, "seed-shared"),
        (&ada.authorization, created_id.as_str()),
        (&cara.authorization, cara_id.as_str()),
    ] {
        let (status, _) = call(
            app,
            auth,
            "PUT",
            &theme_path(id),
            Some(json!({"visibility": "shared"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id}");
    }

    // Summaries expose only chosen display names (never login usernames, ids,
    // emails, or CSS) and exclude the caller's own shared themes.
    let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["Cara Share", "Seed Shared", "Shared One"]);
    assert_eq!(list[0]["owner_display_name"], json!("Cara D"));
    assert_eq!(list[1]["owner_display_name"], json!("No display name"));
    assert_eq!(list[2]["owner_display_name"], json!("No display name"));
    assert_eq!(list[2]["length"], json!(CSS_X.len()));
    let mut keys: Vec<&String> = list[2].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "id",
            "length",
            "name",
            "owner_display_name",
            "revision",
            "updated_at"
        ]
    );
    assert_eq!(
        names(
            &call(app, &ada.authorization, "GET", SHARED_THEMES, None)
                .await
                .1
        ),
        ["Cara Share"]
    );

    // Apply touches only custom CSS + enabled and records save history.
    call(
        app,
        &bob.authorization,
        "PUT",
        MINE,
        Some(json!({
            "theme": "midnight",
            "sidebar_expanded": true,
            "track_popularity_flames": "off",
            "custom_css": {"text": "old { color: black; }", "enabled": false}
        })),
    )
    .await;
    let saves_before = call(app, &bob.authorization, "GET", SAVES, None)
        .await
        .1
        .as_array()
        .unwrap()
        .len();
    let theme_before = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&created_id),
        None,
    )
    .await
    .1;
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/apply", shared_path(&created_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["custom_css"]["text"], json!(CSS_X));
    assert_eq!(body["custom_css"]["enabled"], json!(true));
    assert_eq!(body["theme"], json!("midnight"));
    assert_eq!(body["sidebar_expanded"], json!(true));
    assert_eq!(body["track_popularity_flames"], json!("off"));
    assert_eq!(body["site"]["css"], json!(SITE_CSS));
    assert_eq!(
        call(
            app,
            &ada.authorization,
            "GET",
            &theme_path(&created_id),
            None
        )
        .await
        .1,
        theme_before
    );
    let saves_after = call(app, &bob.authorization, "GET", SAVES, None).await.1;
    assert_eq!(saves_after.as_array().unwrap().len(), saves_before + 1);
    assert_eq!(saves_after[0]["css"], json!(CSS_X));

    // Fork copies privately with fresh-save name rules and the 50-theme cap.
    let (status, fork) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fork}");
    assert_ne!(fork["id"], json!(created_id));
    assert_eq!(
        (
            &fork["name"],
            &fork["content_hash"],
            &fork["visibility"],
            &fork["disabled"]
        ),
        (
            &json!("Shared One"),
            &json!(hash_x),
            &json!("private"),
            &json!(false)
        )
    );
    assert_eq!(
        call(
            app,
            &bob.authorization,
            "POST",
            &format!("{}/fork", shared_path(&created_id)),
            Some(json!({}))
        )
        .await
        .1["error"]["code"],
        json!("CSS_THEME_NAME_TAKEN")
    );
    assert_eq!(
        call(
            app,
            &bob.authorization,
            "POST",
            &format!("{}/fork", shared_path(&created_id)),
            Some(json!({"name": "bad\tname"}))
        )
        .await
        .1["error"]["code"],
        json!("CSS_THEME_NAME_INVALID")
    );
    let cap_user = app.login_user("share-cap").await;
    app.seed_with(
        "WITH RECURSIVE cnt(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM cnt WHERE n < 50) \
         INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, content_hash, created_at, updated_at) \
         SELECT 'share-cap-' || n, ?, 'Cap ' || n, 'cap ' || n, ':root { --c: 1px; }', 1, 'seeded', 1, 1 FROM cnt",
        rusqlite::params![cap_user.user_id],
    )
    .await;
    assert_eq!(
        call(
            app,
            &cap_user.authorization,
            "POST",
            &format!("{}/fork", shared_path(&created_id)),
            Some(json!({}))
        )
        .await
        .1["error"]["code"],
        json!("CSS_THEME_LIMIT_REACHED")
    );

    // Plain users and read_only API keys are forbidden on admin moderation routes.
    for (method, uri) in [
        ("GET", ADMIN_THEMES.to_owned()),
        ("GET", admin_path(&created_id)),
        ("POST", format!("{}/disable", admin_path(&created_id))),
        ("POST", format!("{}/enable", admin_path(&created_id))),
        ("DELETE", admin_path(&created_id)),
    ] {
        assert_eq!(
            call(app, &bob.authorization, method, &uri, None).await.0,
            StatusCode::FORBIDDEN,
            "{method} {uri}"
        );
    }
    for uri in [ADMIN_THEMES.to_owned(), admin_path(&created_id)] {
        assert_eq!(
            call(app, &ro_auth, "GET", &uri, None).await.0,
            StatusCode::FORBIDDEN,
            "read_only GET {uri}"
        );
    }

    // Admin list/detail obey shown_name! privacy; disable/re-enable are
    // idempotent and preserve active CSS/saves; owner cannot bypass disable.
    let (status, admin_list) = call(app, admin, "GET", ADMIN_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{admin_list}");
    assert_eq!(
        names(&admin_list),
        ["Cara Share", "Seed Shared", "Shared One"]
    );
    assert_eq!(admin_list[0]["owner_display_name"], json!("Cara D"));
    assert_eq!(
        admin_list[2]["owner_display_name"],
        json!("No display name")
    );
    assert!(admin_list[2].get("css").is_none());
    let detail = call(app, admin, "GET", &admin_path(&created_id), None)
        .await
        .1;
    assert_eq!(detail["owner_display_name"], json!("No display name"));
    assert_eq!(detail["css"], json!(CSS_X));

    let appearance_before = call(app, &bob.authorization, "GET", MINE, None).await.1;
    let saves_before = call(app, &bob.authorization, "GET", SAVES, None).await.1;
    let (status, disabled) = call(
        app,
        admin,
        "POST",
        &format!("{}/disable", admin_path(&created_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    assert_eq!(disabled["disabled"], json!(true));
    let disabled_at = disabled["updated_at"].clone();
    assert_eq!(
        call(
            app,
            admin,
            "POST",
            &format!("{}/disable", admin_path(&created_id)),
            None
        )
        .await
        .1["updated_at"],
        disabled_at
    );
    assert_eq!(
        names(
            &call(app, &bob.authorization, "GET", SHARED_THEMES, None)
                .await
                .1
        ),
        ["Cara Share", "Seed Shared"]
    );
    assert_eq!(
        call(
            app,
            &bob.authorization,
            "POST",
            &format!("{}/apply", shared_path(&created_id)),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            app,
            &bob.authorization,
            "POST",
            &format!("{}/fork", shared_path(&created_id)),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    // Owner can still rename, update, apply privately, and unshare, never re-share while disabled.
    assert_eq!(
        call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path(&created_id),
            Some(json!({"name": "Shared One Renamed", "css": CSS_Y}))
        )
        .await
        .1["revision"],
        json!(2)
    );
    assert_eq!(
        call(
            app,
            &ada.authorization,
            "POST",
            &format!("{}/apply", theme_path(&created_id)),
            None
        )
        .await
        .1["custom_css"]["text"],
        json!(CSS_Y)
    );
    assert_eq!(
        call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path(&created_id),
            Some(json!({"visibility": "private"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&created_id),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("CSS_THEME_DISABLED"))
    );
    // Re-enable restores a disabled shared theme idempotently without touching active CSS/saves.
    let (status, _) = call(
        app,
        admin,
        "POST",
        &format!("{}/disable", admin_path(&cara_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        names(
            &call(app, &bob.authorization, "GET", SHARED_THEMES, None)
                .await
                .1
        ),
        ["Seed Shared"]
    );
    let (status, enabled) = call(
        app,
        admin,
        "POST",
        &format!("{}/enable", admin_path(&cara_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    assert_eq!(enabled["disabled"], json!(false));
    let enabled_at = enabled["updated_at"].clone();
    assert_eq!(
        call(
            app,
            admin,
            "POST",
            &format!("{}/enable", admin_path(&cara_id)),
            None
        )
        .await
        .1["updated_at"],
        enabled_at
    );
    assert_eq!(
        names(
            &call(app, &bob.authorization, "GET", SHARED_THEMES, None)
                .await
                .1
        ),
        ["Cara Share", "Seed Shared"]
    );
    assert_eq!(
        call(app, &bob.authorization, "GET", MINE, None).await.1,
        appearance_before
    );
    assert_eq!(
        call(app, &bob.authorization, "GET", SAVES, None).await.1,
        saves_before
    );

    // Admin delete removes only the shared row and leaves active CSS/saves intact.
    assert_eq!(
        call(app, admin, "DELETE", &admin_path("seed-shared"), None)
            .await
            .1,
        json!({"success": true})
    );
    assert_eq!(
        call(
            app,
            &ada.authorization,
            "GET",
            &theme_path("seed-shared"),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(app, admin, "DELETE", &admin_path("seed-shared"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(app, &bob.authorization, "GET", MINE, None).await.1,
        appearance_before
    );
    assert_eq!(
        call(app, &bob.authorization, "GET", SAVES, None).await.1,
        saves_before
    );

    // Site switch off: shared list stays readable, apply/fork/css-update refuse, share/unshare still work.
    call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": false})),
    )
    .await;
    assert_eq!(
        names(
            &call(app, &bob.authorization, "GET", SHARED_THEMES, None)
                .await
                .1
        ),
        ["Cara Share"]
    );
    for (method, uri, payload) in [
        ("POST", format!("{}/apply", shared_path(&cara_id)), None),
        (
            "POST",
            format!("{}/fork", shared_path(&cara_id)),
            Some(json!({})),
        ),
        ("PUT", theme_path(&cara_id), Some(json!({"css": CSS_X}))),
    ] {
        let auth = if method == "PUT" {
            &cara.authorization
        } else {
            &bob.authorization
        };
        let (status, body) = call(app, auth, method, &uri, payload).await;
        assert_eq!(
            (status, body["error"]["code"].clone()),
            (StatusCode::FORBIDDEN, json!("CUSTOM_CSS_TURNED_OFF")),
            "{method} {uri}"
        );
    }
    for vis in ["private", "shared"] {
        assert_eq!(
            call(
                app,
                &cara.authorization,
                "PUT",
                &theme_path(&cara_id),
                Some(json!({"visibility": vis}))
            )
            .await
            .0,
            StatusCode::OK
        );
    }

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
