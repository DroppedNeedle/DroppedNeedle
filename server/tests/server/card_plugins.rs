//! Integration tests for plugin card-route opt-in (`[[route]] cards = true`),
//! `GET /api/v3/plugins/card-routes` filtering, and `X-DN-Card-Request` gating
//! on `/api/v3/plugins/ext/{name}/{subpath}`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use droppedneedle_auth::Principal;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_kernel::clock::SystemClock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_kernel::runtime_config::ConfigStore;
use droppedneedle_kernel::runtime_config::crypto::Crypto;
use droppedneedle_kernel::runtime_config::sections::{CodeCardsPolicy, CustomCards};
use droppedneedle_plugins::handlers::{ExtRateLimiter, PluginsDeps, plugin_routes};
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_plugins::protocol::methods;
use droppedneedle_plugins::ticks::{PluginTickLoops, TICK_CANCEL_GRACE};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::ScratchDir;
use crate::common::auth::{test_principal, with_test_principal};
use crate::common::plugin_fakes::{FakeGitHub, FakeLauncher};

fn write_plugin(dir: &Path, folder: &str, manifest: &str) {
    let plugin_dir = dir.join("plugins").join(folder);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();
}

struct Rig {
    _dir: ScratchDir,
    host: Arc<PluginHost>,
    config: Arc<ConfigStore>,
    deps: PluginsDeps,
}

async fn setup_rig(tag: &str) -> Rig {
    let dir = ScratchDir::new(&format!("card-plugins-{tag}"));
    let crypto = Crypto::from_key_bytes(&[9u8; 32]).unwrap();
    let config = Arc::new(ConfigStore::scratch(&dir, crypto).unwrap());
    let launcher = Arc::new(FakeLauncher::new());
    crate::common::migrated_db(&dir.join("app.db"));
    let db = Db::open_for_tests(&dir.join("app.db")).unwrap();
    let platform = crate::common::TestPlatform::on(&db, &dir).build().await;
    let ticks = droppedneedle_plugins::wiring::tick_store(&platform);
    let library =
        crate::common::library::library_core(&platform, JobQueue::new(db, Arc::new(SystemClock)));
    let host = PluginHost::new(
        dir.join("plugins"),
        Arc::clone(&config),
        launcher.clone(),
        ticks.clone(),
        library,
    );

    // Enabled publisher plugin with mixed routes:
    // - user + cards=true
    // - admin + cards=true
    // - user + cards=false (must never be callable via X-DN-Card-Request)
    write_plugin(
        &dir,
        "toy",
        "[plugin]\n\
         name = \"toy\"\n\
         display_name = \"Toy Stats\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:Toy\"\n\
         capabilities = [\"publisher\"]\n\
         [[route]]\n\
         path = \"stats\"\n\
         method = \"GET\"\n\
         auth = \"user\"\n\
         cards = true\n\
         description = \"Live toy stats\"\n\
         [[route]]\n\
         path = \"trigger\"\n\
         method = \"POST\"\n\
         auth = \"admin\"\n\
         cards = true\n\
         description = \"Admin trigger\"\n\
         [[route]]\n\
         path = \"internal\"\n\
         method = \"GET\"\n\
         auth = \"user\"\n",
    );

    // Disabled publisher plugin with cards=true (must never appear in card-routes)
    write_plugin(
        &dir,
        "sleeping",
        "[plugin]\n\
         name = \"sleeping\"\n\
         display_name = \"Sleeping\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:Sleep\"\n\
         capabilities = [\"publisher\"]\n\
         [[route]]\n\
         path = \"ping\"\n\
         method = \"GET\"\n\
         auth = \"user\"\n\
         cards = true\n\
         description = \"Should stay hidden while disabled\"\n",
    );

    host.load_all();
    host.update_settings("toy", true, HashMap::new()).unwrap();
    let conn = launcher.runtime("toy");
    conn.answer(
        methods::ROUTE,
        Ok(json!({ "status": 200, "body": { "from": "toy" } })),
    );

    let remote = FakeGitHub::new();
    let deps = PluginsDeps {
        host: Arc::clone(&host),
        config: Arc::clone(&config),
        github: remote.client(),
        tick_sync: Arc::new(PluginTickLoops::new(
            platform.supervisor.clone(),
            ticks,
            TICK_CANCEL_GRACE,
        )),
        ext_limiter: Arc::new(ExtRateLimiter::new()),
        custom_cards: config.live(),
        clock: Arc::new(SystemClock),
    };

    Rig {
        _dir: dir,
        host,
        config,
        deps,
    }
}

fn principal(role: Role, id: &str) -> Principal {
    test_principal(id, role, "sess-card-plugins", SessionKind::Standard)
}

async fn call_router(
    deps: &PluginsDeps,
    who: Principal,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let router = with_test_principal(plugin_routes().with_state(deps.clone()).into_router(), who);
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = match body {
        Some(json_body) => builder
            .header("content-type", "application/json")
            .body(Body::from(json_body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = router.oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

#[tokio::test]
async fn card_routes_listing_filters_by_role_policy_and_allowlist() {
    let rig = setup_rig("list").await;
    let admin = principal(Role::Admin, "admin-1");
    let member = principal(Role::User, "member-1");

    // Default CustomCards: AdminsOnly, empty allowlist
    let (status, admin_list) = call_router(
        &rig.deps,
        admin.clone(),
        "GET",
        "/api/v3/plugins/card-routes",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{admin_list}");
    let routes = admin_list["routes"].as_array().unwrap();
    assert_eq!(
        routes.len(),
        2,
        "only enabled plugin cards=true routes: {admin_list}"
    );
    assert_eq!(routes[0]["key"], "toy:GET:stats");
    assert_eq!(routes[0]["display_name"], "Toy Stats");
    assert_eq!(routes[0]["description"], "Live toy stats");
    assert_eq!(routes[0]["auth"], "user");
    assert_eq!(routes[0]["allowed"], false);
    assert_eq!(routes[1]["key"], "toy:POST:trigger");
    assert_eq!(routes[1]["auth"], "admin");
    assert_eq!(routes[1]["allowed"], false);

    // Member sees nothing until allowlisted
    let (status, member_list) = call_router(
        &rig.deps,
        member.clone(),
        "GET",
        "/api/v3/plugins/card-routes",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member_list}");
    assert_eq!(member_list["routes"].as_array().unwrap().len(), 0);

    // Allowlist both routes under AdminsOnly
    rig.config
        .save(CustomCards {
            code_cards_policy: CodeCardsPolicy::AdminsOnly,
            allowed_plugin_card_routes: vec![
                "toy:GET:stats".to_owned(),
                "toy:POST:trigger".to_owned(),
            ],
        })
        .await
        .unwrap();

    // Admin sees both as allowed=true
    let (status, admin_list) = call_router(
        &rig.deps,
        admin.clone(),
        "GET",
        "/api/v3/plugins/card-routes",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        admin_list["routes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["allowed"] == true)
    );

    // Member sees ONLY auth="user" allowlisted route (not admin trigger)
    let (status, member_list) = call_router(
        &rig.deps,
        member.clone(),
        "GET",
        "/api/v3/plugins/card-routes",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{member_list}");
    let m_routes = member_list["routes"].as_array().unwrap();
    assert_eq!(m_routes.len(), 1);
    assert_eq!(m_routes[0]["key"], "toy:GET:stats");

    // Policy off -> member sees empty list
    rig.config
        .save(CustomCards {
            code_cards_policy: CodeCardsPolicy::Off,
            allowed_plugin_card_routes: vec!["toy:GET:stats".to_owned()],
        })
        .await
        .unwrap();
    let (status, member_off) = call_router(
        &rig.deps,
        member,
        "GET",
        "/api/v3/plugins/card-routes",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(member_off["routes"].as_array().unwrap().len(), 0);

    rig.host.stop_all().await;
}

#[tokio::test]
async fn card_request_header_enforces_opt_in_allowlist_and_policy_without_affecting_normal_calls() {
    let rig = setup_rig("ext-gate").await;
    let admin = principal(Role::Admin, "admin-1");
    let member = principal(Role::User, "member-1");
    let card_hdr = [("x-dn-card-request", "1")];

    // 1. Default (empty allowlist): card request is refused with 403, normal call gets 200
    let (st_card, _) = call_router(
        &rig.deps,
        admin.clone(),
        "GET",
        "/api/v3/plugins/ext/toy/stats",
        &card_hdr,
        None,
    )
    .await;
    assert_eq!(st_card, StatusCode::FORBIDDEN);

    let (st_normal, body_normal) = call_router(
        &rig.deps,
        member.clone(),
        "GET",
        "/api/v3/plugins/ext/toy/stats",
        &[],
        None,
    )
    .await;
    assert_eq!(st_normal, StatusCode::OK, "{body_normal}");

    // 2. Allowlist stats, trigger, AND internal (even though internal has cards=false!)
    rig.config
        .save(CustomCards {
            code_cards_policy: CodeCardsPolicy::AdminsOnly,
            allowed_plugin_card_routes: vec![
                "toy:GET:stats".to_owned(),
                "toy:POST:trigger".to_owned(),
                "toy:GET:internal".to_owned(),
            ],
        })
        .await
        .unwrap();

    // Under AdminsOnly: member's house card calling auth="user" + cards=true + allowlisted -> 200!
    let (st_member_stats, body) = call_router(
        &rig.deps,
        member.clone(),
        "GET",
        "/api/v3/plugins/ext/toy/stats",
        &card_hdr,
        None,
    )
    .await;
    assert_eq!(st_member_stats, StatusCode::OK, "{body}");
    assert_eq!(body["from"], "toy");

    // Admin calling auth="admin" + cards=true + allowlisted -> 200; member -> 403
    let (st_admin_trig, _) = call_router(
        &rig.deps,
        admin.clone(),
        "POST",
        "/api/v3/plugins/ext/toy/trigger",
        &card_hdr,
        Some(json!({})),
    )
    .await;
    assert_eq!(st_admin_trig, StatusCode::OK);

    let (st_member_trig, _) = call_router(
        &rig.deps,
        member.clone(),
        "POST",
        "/api/v3/plugins/ext/toy/trigger",
        &card_hdr,
        Some(json!({})),
    )
    .await;
    assert_eq!(st_member_trig, StatusCode::FORBIDDEN);

    // cards=false route is STILL refused for card requests even if key is in allowlist!
    let (st_internal_card, _) = call_router(
        &rig.deps,
        admin.clone(),
        "GET",
        "/api/v3/plugins/ext/toy/internal",
        &card_hdr,
        None,
    )
    .await;
    assert_eq!(st_internal_card, StatusCode::FORBIDDEN);

    // Normal request without X-DN-Card-Request still reaches `internal`!
    let (st_internal_normal, _) = call_router(
        &rig.deps,
        member.clone(),
        "GET",
        "/api/v3/plugins/ext/toy/internal",
        &[],
        None,
    )
    .await;
    assert_eq!(st_internal_normal, StatusCode::OK);

    // 3. Policy Off -> card request refused with 403 even when allowlisted, normal call still 200
    rig.config
        .save(CustomCards {
            code_cards_policy: CodeCardsPolicy::Off,
            allowed_plugin_card_routes: vec!["toy:GET:stats".to_owned()],
        })
        .await
        .unwrap();
    let (st_off_card, _) = call_router(
        &rig.deps,
        admin,
        "GET",
        "/api/v3/plugins/ext/toy/stats",
        &card_hdr,
        None,
    )
    .await;
    assert_eq!(st_off_card, StatusCode::FORBIDDEN);

    let (st_off_normal, _) = call_router(
        &rig.deps,
        member,
        "GET",
        "/api/v3/plugins/ext/toy/stats",
        &[],
        None,
    )
    .await;
    assert_eq!(st_off_normal, StatusCode::OK);

    rig.host.stop_all().await;
}
