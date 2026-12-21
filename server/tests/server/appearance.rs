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

/// Shared themes: an owner shares and unshares explicitly, a private theme
/// answers 404 to everyone else on every shared and admin path, signed-in
/// users browse, apply and fork shared themes, and an admin lists, reviews,
/// disables and deletes shared themes without touching anyone's current CSS
/// or save history. A disabled theme stays visible to its owner, cannot be
/// re-shared, and still renames, updates, applies as the owner's own and
/// deletes; sharing is allowed while the site switch is off, like a rename,
/// while apply and fork are refused.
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

    let (status, created) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Shared One", "css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["visibility"], json!("private"), "{created}");
    assert_eq!(created["disabled"], json!(false), "{created}");
    let created_id = created["id"].as_str().unwrap().to_owned();
    let hash_x = created["content_hash"].as_str().unwrap().to_owned();

    let (status, secret) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Secret Drawer", "css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{secret}");
    let secret_id = secret["id"].as_str().unwrap().to_owned();

    let (status, zebra) = call(
        app,
        &ada.authorization,
        "POST",
        THEMES,
        Some(json!({"name": "Zebra Share", "css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{zebra}");
    let zebra_id = zebra["id"].as_str().unwrap().to_owned();

    // A seeded theme carries a stamp the clock cannot confuse with now, so
    // the visibility bumps and no-ops below read exactly.
    app.seed_with(
        "INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, \
         content_hash, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 1, 'seeded', 1000, 1000)",
        rusqlite::params![
            "seed-shared",
            ada.user_id,
            "Seed Shared",
            "seed shared",
            CSS_X
        ],
    )
    .await;

    // Nothing is shared yet: the shared list is empty, the admin list is
    // empty, and every non-owner path to a private id answers 404.
    let (status, body) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]), "{body}");
    let (status, body) = call(app, admin, "GET", ADMIN_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]), "{body}");
    for (method, uri, payload) in [
        ("POST", format!("{}/apply", shared_path(&created_id)), None),
        (
            "POST",
            format!("{}/fork", shared_path(&created_id)),
            Some(json!({})),
        ),
        (
            "POST",
            format!("{}/apply", shared_path("missing-theme")),
            None,
        ),
        (
            "POST",
            format!("{}/fork", shared_path("missing-theme")),
            Some(json!({})),
        ),
    ] {
        let (status, body) = call(app, &bob.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        not_found(&body);
    }
    for (method, uri, payload) in [
        (
            "PUT",
            theme_path(&created_id),
            Some(json!({"visibility": "shared"})),
        ),
        ("GET", theme_path(&created_id), None),
        ("DELETE", theme_path(&created_id), None),
    ] {
        let (status, body) = call(app, &bob.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        not_found(&body);
    }
    for (method, uri) in [
        ("GET", admin_path(&created_id)),
        ("GET", admin_path("missing-theme")),
        ("POST", format!("{}/disable", admin_path("missing-theme"))),
        ("DELETE", admin_path("missing-theme")),
    ] {
        let (status, body) = call(app, admin, method, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        not_found(&body);
    }

    // Sharing bumps updated_at only on a real change; revision and hash stay.
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], json!("shared"), "{body}");
    assert_eq!(body["disabled"], json!(false), "{body}");
    assert_eq!(body["revision"], json!(1), "{body}");
    assert_eq!(body["content_hash"], json!("seeded"), "{body}");
    let shared_at = body["updated_at"].as_i64().unwrap();
    assert!(shared_at > 1000, "sharing did not stamp: {body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["updated_at"],
        json!(shared_at),
        "a no-op wrote: {body}"
    );
    // Bob sees it in his shared list; ada does not see her own there.
    let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["Seed Shared"], "{list}");
    let (status, list) = call(app, &ada.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!([]), "{list}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], json!("private"), "{body}");
    let private_at = body["updated_at"].clone();
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["updated_at"], private_at, "a no-op wrote: {body}");
    // Unshared, it leaves bob's shared list too.
    let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list, json!([]), "{list}");
    // Share it again for the browse below.
    let (status, _) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path("seed-shared"),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for id in [&created_id, &zebra_id] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path(id),
            Some(json!({"visibility": "shared"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["visibility"], json!("shared"), "{body}");
        assert_eq!(body["revision"], json!(1), "{body}");
    }

    // The shared list: shared and not disabled only, alphabetical, summaries
    // with the owner's display name and no sheet, user id or email.
    let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["Seed Shared", "Shared One", "Zebra Share"]);
    for summary in list.as_array().unwrap() {
        let mut keys: Vec<&String> = summary.as_object().unwrap().keys().collect();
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
            summary["owner_display_name"],
            json!("share-ada"),
            "{summary}"
        );
    }
    assert_eq!(list[1]["length"], json!(CSS_X.len()), "{list}");
    // Ada's own shared themes are not in her shared list; they stay in her
    // own list, marked shared.
    let (status, own_shared) = call(app, &ada.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{own_shared}");
    assert_eq!(own_shared, json!([]), "{own_shared}");
    let (status, own) = call(app, &ada.authorization, "GET", THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert!(names(&own).iter().any(|name| name == "Shared One"), "{own}");
    assert_eq!(
        own.as_array()
            .unwrap()
            .iter()
            .find(|theme| theme["name"] == "Shared One")
            .unwrap()["visibility"],
        json!("shared"),
        "{own}"
    );

    // Applying a shared theme goes through the usual save: only the CSS and
    // its switch change, the shared row is untouched, history is kept.
    let (status, body) = call(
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
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, saves_before) = call(app, &bob.authorization, "GET", SAVES, None).await;
    let (_, theme_before) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&created_id),
        None,
    )
    .await;
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/apply", shared_path(&created_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["custom_css"]["text"], json!(CSS_X), "{body}");
    assert_eq!(body["custom_css"]["enabled"], json!(true), "{body}");
    assert_eq!(body["theme"], json!("midnight"), "{body}");
    assert_eq!(body["sidebar_expanded"], json!(true), "{body}");
    assert_eq!(body["track_popularity_flames"], json!("off"), "{body}");
    assert_eq!(body["site"]["css"], json!(SITE_CSS), "{body}");
    let (_, theme_after) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&created_id),
        None,
    )
    .await;
    assert_eq!(
        theme_after, theme_before,
        "applying rewrote the shared theme"
    );
    let (_, saves_after) = call(app, &bob.authorization, "GET", SAVES, None).await;
    assert_eq!(saves_after.as_array().unwrap()[0]["css"], json!(CSS_X));
    assert_eq!(
        saves_after.as_array().unwrap().len(),
        saves_before.as_array().unwrap().len() + 1
    );

    // Forking makes a new private theme of the caller's; the original is
    // unchanged, and the name rules of a fresh save apply.
    let (status, fork) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fork}");
    assert_ne!(fork["id"], json!(created_id), "{fork}");
    assert_eq!(fork["name"], json!("Shared One"), "{fork}");
    assert_eq!(fork["css"], json!(CSS_X), "{fork}");
    assert_eq!(fork["revision"], json!(1), "{fork}");
    assert_eq!(fork["content_hash"], json!(hash_x), "{fork}");
    assert_eq!(fork["visibility"], json!("private"), "{fork}");
    assert_eq!(fork["disabled"], json!(false), "{fork}");
    let fork_id = fork["id"].as_str().unwrap().to_owned();
    let (status, body) = call(app, &bob.authorization, "GET", &theme_path(&fork_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_TAKEN"));
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({"name": "  My Copy  "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], json!("My Copy"), "{body}");
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({"name": "my copy"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_TAKEN"));
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({"name": "bad\tname"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_NAME_INVALID"));
    let (_, theme_after) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&created_id),
        None,
    )
    .await;
    assert_eq!(
        theme_after, theme_before,
        "forking rewrote the shared theme"
    );

    // The 50-theme cap binds a fork like a fresh save.
    let cap_user = app.login_user("share-cap").await;
    app.seed_with(
        "WITH RECURSIVE cnt(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM cnt WHERE n < 50) \
         INSERT INTO app_css_themes (id, user_id, name, name_folded, css, revision, \
         content_hash, created_at, updated_at) \
         SELECT 'share-cap-' || n, ?, 'Cap ' || n, 'cap ' || n, ':root { --c: 1px; }', \
         1, 'seeded', 1, 1 FROM cnt",
        rusqlite::params![cap_user.user_id],
    )
    .await;
    let (status, body) = call(
        app,
        &cap_user.authorization,
        "POST",
        &format!("{}/fork", shared_path(&created_id)),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_LIMIT_REACHED"));

    // Admins list and review shared themes only; a private theme answers 404
    // and a plain user answers 403.
    let (status, body) = call(app, &bob.authorization, "GET", ADMIN_THEMES, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, list) = call(app, admin, "GET", ADMIN_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["Seed Shared", "Shared One", "Zebra Share"]);
    for summary in list.as_array().unwrap() {
        assert_eq!(summary["disabled"], json!(false), "{summary}");
        assert_eq!(
            summary["owner_display_name"],
            json!("share-ada"),
            "{summary}"
        );
        assert!(summary.get("css").is_none(), "{summary}");
    }
    let (status, detail) = call(app, admin, "GET", &admin_path(&created_id), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["css"], json!(CSS_X), "{detail}");
    assert_eq!(detail["disabled"], json!(false), "{detail}");
    let (status, body) = call(
        app,
        &bob.authorization,
        "GET",
        &admin_path(&created_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = call(app, admin, "GET", &admin_path(&secret_id), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    not_found(&body);

    // Disabling hides the theme from every shared path, idempotently; the
    // owner still sees it, can rename, update and delete it, and unshare it,
    // but cannot share it again. Nobody's current CSS or saves change.
    let (_, appearance_before) = call(app, &bob.authorization, "GET", MINE, None).await;
    let (_, saves_before) = call(app, &bob.authorization, "GET", SAVES, None).await;
    let (status, body) = call(
        app,
        admin,
        "POST",
        &format!("{}/disable", admin_path(&created_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["disabled"], json!(true), "{body}");
    assert_eq!(body["css"], json!(CSS_X), "{body}");
    let disabled_at = body["updated_at"].clone();
    let (status, body) = call(
        app,
        admin,
        "POST",
        &format!("{}/disable", admin_path(&created_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["disabled"], json!(true), "{body}");
    assert_eq!(
        body["updated_at"], disabled_at,
        "a second disable wrote: {body}"
    );

    let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["Seed Shared", "Zebra Share"]);
    for (method, uri, payload) in [
        ("POST", format!("{}/apply", shared_path(&created_id)), None),
        (
            "POST",
            format!("{}/fork", shared_path(&created_id)),
            Some(json!({})),
        ),
    ] {
        let (status, body) = call(app, &bob.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        not_found(&body);
    }
    let (status, body) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path(&created_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], json!("shared"), "{body}");
    assert_eq!(body["disabled"], json!(true), "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&created_id),
        Some(json!({"name": "Shared One Renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rename while disabled: {body}");
    assert_eq!(body["disabled"], json!(true), "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&created_id),
        Some(json!({"css": CSS_Y})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "CSS update while disabled: {body}");
    assert_eq!(body["revision"], json!(2), "{body}");
    // The owner may still apply it as her own theme while it is disabled.
    let (status, body) = call(
        app,
        &ada.authorization,
        "POST",
        &format!("{}/apply", theme_path(&created_id)),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "owner applies own disabled theme: {body}"
    );
    assert_eq!(body["custom_css"]["text"], json!(CSS_Y), "{body}");
    assert_eq!(body["custom_css"]["enabled"], json!(true), "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&created_id),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_DISABLED"), "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&created_id),
        Some(json!({"visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unshare while disabled: {body}");
    assert_eq!(body["visibility"], json!("private"), "{body}");
    assert_eq!(body["disabled"], json!(true), "{body}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&created_id),
        Some(json!({"visibility": "shared"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("CSS_THEME_DISABLED"), "{body}");
    let (_, body) = call(app, &bob.authorization, "GET", MINE, None).await;
    assert_eq!(body, appearance_before, "disabling rewrote a current CSS");
    let (_, body) = call(app, &bob.authorization, "GET", SAVES, None).await;
    assert_eq!(body, saves_before, "disabling rewrote save history");

    // Deleting a shared theme as an admin removes the row and nothing else;
    // a private theme answers 404 and a plain user 403.
    let (status, body) = call(app, admin, "DELETE", &admin_path("seed-shared"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"success": true}), "{body}");
    let (status, body) = call(
        app,
        &bob.authorization,
        "POST",
        &format!("{}/apply", shared_path("seed-shared")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    not_found(&body);
    // Gone from the shared list too: only Zebra Share remains shared.
    let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(names(&list), ["Zebra Share"], "{list}");
    let (status, body) = call(
        app,
        &ada.authorization,
        "GET",
        &theme_path("seed-shared"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(app, admin, "DELETE", &admin_path("seed-shared"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(app, admin, "DELETE", &admin_path(&secret_id), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    not_found(&body);
    let (status, body) = call(
        app,
        &bob.authorization,
        "DELETE",
        &admin_path(&zebra_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (_, body) = call(app, &bob.authorization, "GET", MINE, None).await;
    assert_eq!(body, appearance_before, "deleting rewrote a current CSS");
    let (_, body) = call(app, &bob.authorization, "GET", SAVES, None).await;
    assert_eq!(body, saves_before, "deleting rewrote save history");

    // While the site switch is off, shared themes stay readable, apply and
    // fork refuse, and the owner may still share and unshare.
    let (status, body) = call(
        app,
        admin,
        "PUT",
        SITE,
        Some(json!({"site_css": SITE_CSS, "allow_user_css": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(names(&body), ["Zebra Share"]);
    for (method, uri, payload) in [
        ("POST", format!("{}/apply", shared_path(&zebra_id)), None),
        (
            "POST",
            format!("{}/fork", shared_path(&zebra_id)),
            Some(json!({})),
        ),
    ] {
        let (status, body) = call(app, &bob.authorization, method, &uri, payload).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
        assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TURNED_OFF"));
    }
    for visibility in ["private", "shared"] {
        let (status, body) = call(
            app,
            &ada.authorization,
            "PUT",
            &theme_path(&zebra_id),
            Some(json!({"visibility": visibility})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "share while off: {body}");
        assert_eq!(body["visibility"], json!(visibility), "{body}");
        let (status, list) = call(app, &bob.authorization, "GET", SHARED_THEMES, None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        if visibility == "private" {
            assert_eq!(list, json!([]), "{list}");
        } else {
            assert_eq!(names(&list), ["Zebra Share"], "{list}");
        }
    }
    let (status, body) = call(
        app,
        &ada.authorization,
        "PUT",
        &theme_path(&zebra_id),
        Some(json!({"css": CSS_X})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("CUSTOM_CSS_TURNED_OFF"));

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
