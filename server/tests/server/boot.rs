//! The production graph: `bootstrap::build_with` on an empty data
//! directory, served over real TCP, then stopped through
//! `bootstrap::serve`. Every outside address is closed or a local listener.

use std::{
    convert::Infallible,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{body::Body, routing::get};
use droppedneedle::bootstrap;
use droppedneedle_acquire::wiring::RecoveryError;
use droppedneedle_kernel::{
    config::AppConfig,
    db::{DbConfig, Lane, backup::RESTORE_MARKER, open_runtime},
    runtime_config::{
        ConfigStore, Crypto, Section,
        sections::{PublicAddress, SecuritySettings},
    },
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use tower::ServiceExt as _;

use crate::common::{ScratchDir, auth::AuthRig, closed_outbound, outbound_at};

fn scratch(name: &str) -> ScratchDir {
    ScratchDir::new(&format!("boot-{name}"))
}

/// Config rooted at `dir`, with breach screening off so setup never
/// dials the network.
fn config_in(dir: &Path) -> AppConfig {
    let config = AppConfig::with_root(0, dir);
    let store = stored_settings(&config);
    let mut security: SecuritySettings = store.get().unwrap();
    security.hibp_check = false;
    store.save_blocking(security).unwrap();
    config
}

/// The settings of a server that is not running.
fn stored_settings(config: &AppConfig) -> ConfigStore {
    crate::common::app_settings(config)
}

/// The production graph with nothing listening at any outside address.
async fn build(
    config: AppConfig,
) -> Result<(axum::Router, bootstrap::Background), bootstrap::BootError> {
    let built = bootstrap::build_with(config, closed_outbound()).await?;
    Ok((built.router, built.background))
}

/// [`build`] right after a host command. The command lets go of the data
/// lock before it returns, but a process another test in this binary is
/// starting at that moment holds a copy of every open file until it runs
/// its program, the lock file's included, so the lock can still read as
/// held for a moment. The server's own start is refused while it does.
async fn build_after_host_command(config: &AppConfig) -> (axum::Router, bootstrap::Background) {
    use droppedneedle_kernel::db::datalock::DataLockError;
    let deadline = Instant::now() + crate::common::PATIENCE;
    loop {
        match build(config.clone()).await {
            Ok(built) => return built,
            Err(bootstrap::BootError::DataLock(DataLockError::Held { .. }))
                if Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("the app builds: {error:?}"),
        }
    }
}

struct Running {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    server: JoinHandle<bootstrap::Stopped>,
}

async fn start(router: axum::Router, background: bootstrap::Background) -> Running {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, signal) = oneshot::channel::<()>();
    let server = tokio::spawn(bootstrap::serve(listener, router, background, async {
        let _ = signal.await;
    }));
    Running {
        address,
        stop,
        server,
    }
}

impl Running {
    /// Stop the server and wait for it. Shutdown bounds itself by the
    /// grace, but on a loaded host the database close after it has taken
    /// half a minute, so the wait is bounded by the tests' patience.
    async fn shut_down(self) {
        let _ = self.stop.send(());
        let stopped = tokio::time::timeout(crate::common::PATIENCE, self.server)
            .await
            .expect("shutdown is bounded")
            .unwrap();
        assert!(stopped.outcome.is_ok(), "{:?}", stopped.outcome);
    }
}

/// Wait until nothing in this process holds the database of `config` or its
/// data lock: a stopped server's last steps may still run past its
/// shutdown, and a store the test opened closes on its own thread. A host
/// command meets a server that is gone, as it does once the process exits.
async fn let_go(config: &AppConfig) {
    let deadline = Instant::now() + crate::common::PATIENCE;
    while crate::persist_runtime::open_handles(&config.library_db_path) > 0 {
        assert!(
            Instant::now() < deadline,
            "the database is still held after the server stopped"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn production_graph_boots_on_an_empty_dir_and_answers() {
    let dir = scratch("graph");
    let (router, background) = build(config_in(&dir)).await.unwrap();
    let running = start(router, background).await;
    let client = reqwest::Client::new();

    let health = client
        .get(format!("http://{}/health", running.address))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
    assert!(health.headers().contains_key("x-request-id"));
    #[allow(clippy::disallowed_methods)] // Loopback test reads setup status from its own server.
    let status = client
        .get(format!(
            "http://{}/api/v3/auth/setup/status",
            running.address
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(
        status,
        serde_json::json!({"setup_required": true, "code_required": false}),
        "a new install's setup needs no code"
    );
    running.shut_down().await;
}

/// A server started fresh from v2 keeps v2's files in `v2-backup` and has
/// no account. Its first-admin setup asks for the code logged at this
/// start, so a restart never locks the owner out, and whoever reaches the
/// page first without the code cannot take the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_fresh_start_setup_asks_for_the_code_logged_at_boot() {
    use tracing::instrument::WithSubscriber as _;

    let dir = scratch("setup-code");
    let config = config_in(&dir);
    std::fs::create_dir_all(config.config_dir().join("v2-backup")).unwrap();
    let (dispatch, logged) = crate::common::logs::warnings();
    let (router, background) = build(config).with_subscriber(dispatch).await.unwrap();
    let code = String::from_utf8_lossy(&logged.lock().unwrap())
        .lines()
        .filter(|line| line.contains("first-admin setup code"))
        .find_map(|line| line.split("_code=").nth(1))
        .and_then(|code| code.split_whitespace().next())
        .expect("the setup code is logged")
        .to_owned();
    let running = start(router, background).await;
    let client = reqwest::Client::new();
    let address = running.address;
    let status = || async {
        #[allow(clippy::disallowed_methods)]
        // Loopback test reads setup status from its own server.
        let text = client
            .get(format!("http://{address}/api/v3/auth/setup/status"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let setup = |code: Option<&str>| {
        let mut body =
            serde_json::json!({"username": "owner", "password": "a long fresh password"});
        if let Some(code) = code {
            body["code"] = serde_json::json!(code);
        }
        client
            .post(format!("http://{address}/api/v3/auth/setup"))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
    };
    assert_eq!(
        status().await,
        serde_json::json!({"setup_required": true, "code_required": true})
    );
    assert_eq!(setup(None).await.unwrap().status(), 401);
    let made = setup(Some(&code.to_lowercase())).await.unwrap();
    assert_eq!(made.status(), 201, "the code logged at this start works");
    assert_eq!(
        status().await,
        serde_json::json!({"setup_required": false, "code_required": false})
    );
    running.shut_down().await;
}

/// A database the replaced migration chain left at its last number is
/// backed up before the bridge moves it onto the baseline: one backup at
/// that stamp, still holding `_sqlx_migrations`, and the live file at the
/// baseline. A database older than that is refused before anything is
/// written, the backups folder included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn database_one_version_behind_is_backed_up_before_migrating() {
    use droppedneedle_kernel::db::{Chain, migrate_file};
    use droppedneedle_kernel::schema::{BRIDGE_FROM, MIGRATIONS, latest_version};

    let dir = scratch("upgrade");
    let db_path = dir.join("cache").join("library.db");
    let backups_dir = dir.join("cache").join("backups");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    // The old chain's last schema is the baseline: later migrations must
    // still run across the bridge.
    migrate_file(&db_path, &Chain::new(&MIGRATIONS[..1], None)).unwrap();
    let restamp = |stamp: i64| {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS _sqlx_migrations (version BIGINT PRIMARY KEY, \
                 description TEXT NOT NULL, installed_on TIMESTAMP NOT NULL DEFAULT \
                 CURRENT_TIMESTAMP, success BOOLEAN NOT NULL, checksum BLOB NOT NULL, \
                 execution_time BIGINT NOT NULL)",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", stamp)
            .unwrap();
    };
    let read = |path: &Path| {
        let connection = rusqlite::Connection::open(path).unwrap();
        let stamp: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let bookkeeping: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = '_sqlx_migrations'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        (stamp, bookkeeping)
    };
    let backups = || -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(&backups_dir)
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| path.to_string_lossy().ends_with(".db.gz"))
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        found
    };

    restamp(BRIDGE_FROM);
    let runtime = open_runtime(&DbConfig::new(
        &db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .unwrap();
    runtime.shutdown().await;
    let taken = backups();
    assert_eq!(taken.len(), 1, "{taken:?}");
    let unpacked = dir.join("unpacked.db");
    std::io::copy(
        &mut flate2::read::GzDecoder::new(std::fs::File::open(&taken[0]).unwrap()),
        &mut std::fs::File::create(&unpacked).unwrap(),
    )
    .unwrap();
    assert_eq!(
        read(&unpacked),
        (BRIDGE_FROM, 1),
        "the backup holds the database as the bridge found it"
    );
    assert_eq!(read(&db_path), (latest_version(), 0));

    restamp(BRIDGE_FROM - 1);
    let refused = open_runtime(&DbConfig::new(
        &db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .unwrap_err();
    assert!(
        matches!(
            refused,
            droppedneedle_kernel::db::DbError::Schema(
                droppedneedle_kernel::db::SchemaError::TooOld { .. }
            )
        ),
        "{refused:?}"
    );
    assert_eq!(backups(), taken, "a refused stamp takes no backup");
    assert_eq!(
        read(&db_path),
        (BRIDGE_FROM - 1, 1),
        "the file is as it was"
    );
}

/// A running offline import holds the data lock exclusively, and a running
/// server holds the server lock: either way boot refuses the folder before
/// it opens, backs up or migrates the database. Once the other server has
/// stopped, the folder boots again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_refuses_a_data_folder_another_process_holds() {
    {
        let dir = scratch("locked");
        let config = AppConfig::with_root(0, &dir);
        let db_path = config.library_db_path.clone();
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let _import = droppedneedle_kernel::db::datalock::DataLock::exclusive(&db_path).unwrap();
        let refused = build(config).await;
        assert!(
            matches!(refused, Err(bootstrap::BootError::DataLock(_))),
            "boot must refuse a held database"
        );
        assert!(!db_path.exists(), "the database was opened under the lock");
    }

    let dir = scratch("second-server");
    let config = AppConfig::with_root(0, &dir);
    let db_path = config.library_db_path.clone();
    // The running server's lock, taken by file name the way the server takes
    // it, so the test does not lean on the code it checks.
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let running = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(db_path.with_file_name("library.db.server.lock"))
        .unwrap();
    running.try_lock().unwrap();
    let Err(refused) = build(config.clone()).await else {
        panic!("boot must refuse a second server on a running folder");
    };
    assert!(
        matches!(refused, bootstrap::BootError::DataLock(_)),
        "{refused}"
    );
    assert!(
        refused.to_string().contains("library.db.server.lock"),
        "{refused}"
    );
    assert!(!db_path.exists(), "the refused boot opened the database");
    drop(running);
    let (router, background) = build(config).await.unwrap();
    start(router, background).await.shut_down().await;
}

/// A restore that stopped after placing the undo folder and before the
/// database leaves its marker: boot refuses the folder, naming it and the
/// way back, and creates no empty database over the restored undo copies.
/// A marker left beside a placed database does not stop the boot and is
/// left where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_refuses_a_folder_an_unfinished_restore_left() {
    let dir = scratch("unfinished-restore");
    let config = AppConfig::with_root(0, &dir);
    let db_dir = config.library_db_path.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(db_dir.join("undo")).unwrap();
    std::fs::write(db_dir.join(RESTORE_MARKER), b"").unwrap();
    let db_path = config.library_db_path.clone();

    let Err(refused) = build(config).await else {
        panic!("boot must refuse a folder an unfinished restore left");
    };
    let message = refused.to_string();
    assert!(
        message.contains("did not finish")
            && message.contains(&db_dir.display().to_string())
            && message.contains("droppedneedle-tool restore"),
        "{message}"
    );
    assert!(!db_path.exists(), "a database was created");

    let placed = scratch("restore-marker-left");
    let config = config_in(&placed);
    let marker = config
        .library_db_path
        .parent()
        .unwrap()
        .join(RESTORE_MARKER);
    std::fs::write(&marker, b"").unwrap();
    let (router, background) = build(config)
        .await
        .expect("a marker beside a placed database does not stop the boot");
    start(router, background).await.shut_down().await;
    assert!(marker.exists(), "boot removed the marker");
}

/// Startup recovery as boot runs it: a busy answer from the reader pool is
/// waited out and the boot goes on once the reader frees, while a failure
/// of any other kind stops the boot at once with the stage named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_recovery_waits_out_a_busy_reader_and_stops_on_a_real_failure() {
    let dir = scratch("recovery-busy");
    let config = config_in(&dir);
    // One reader and a short checkout limit, so the busy answer comes
    // without the real five-second wait.
    let mut db = DbConfig::new(
        &config.library_db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_read_wait(Duration::from_millis(100));
    db.readers = 1;
    let runtime = open_runtime(&db).await.unwrap();
    let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
        .config(config.clone())
        .settings(Arc::new(stored_settings(&config)))
        .build()
        .await;
    let auth = AuthRig::on(&platform);
    let (library, _) = crate::common::library::library_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        auth.deps.clone(),
        &library,
        &crate::common::bundles::collections_at(&platform).stores,
    );
    // The test holds the only reader through the first run, as a swapping
    // host would, and gives it back once that run has answered.
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let reader_db = runtime.db().clone();
    let holder = tokio::spawn(async move {
        reader_db
            .read("test.hold", move |_| {
                started_tx.send(()).ok();
                release_rx.recv().ok();
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
    });
    tokio::task::spawn_blocking(move || started_rx.recv())
        .await
        .unwrap()
        .expect("the reader checks out");
    let release = Mutex::new(Some(release_tx));
    let runs = AtomicUsize::new(0);
    let step = || {
        let (acquire, runs, release) = (&acquire, &runs, &release);
        async move {
            let outcome = acquire.run_recovery().await;
            runs.fetch_add(1, Ordering::SeqCst);
            release.lock().unwrap().take();
            outcome
        }
    };

    let recovered =
        bootstrap::wait_out_busy("acquire recovery", RecoveryError::is_busy, step).await;
    assert!(recovered.is_ok(), "{recovered:?}");
    assert_eq!(runs.load(Ordering::SeqCst), 2, "the busy run ran again");
    holder.await.unwrap().unwrap();

    crate::common::break_schema(
        runtime.db(),
        "ALTER TABLE request_history RENAME TO request_history_gone",
    )
    .await;
    runs.store(0, Ordering::SeqCst);
    let refused = bootstrap::wait_out_busy("acquire recovery", RecoveryError::is_busy, step).await;
    assert!(
        matches!(
            &refused,
            Err(bootstrap::BootError::Stage {
                stage: "acquire recovery",
                ..
            })
        ),
        "{refused:?}"
    );
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "a real failure is not run again"
    );
    drop(acquire);
    runtime.shutdown().await;
}

/// The session cookie is `Secure` once the server knows the sign-in came
/// over HTTPS: from a trusted TLS proxy, or from a stated https address.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_over_https_sets_a_secure_cookie() {
    login_behind_a_trusted_tls_proxy_sets_a_secure_cookie().await;
    the_answer_to_a_login_from_a_stated_https_address_sets_a_secure_cookie().await;
}

/// The trusted proxy case of [`a_login_over_https_sets_a_secure_cookie`].
async fn login_behind_a_trusted_tls_proxy_sets_a_secure_cookie() {
    let dir = scratch("proxy");
    let (router, background) = build(config_in(&dir)).await.unwrap();
    let running = start(router, background).await;
    let client = reqwest::Client::new();
    let credentials = serde_json::json!({"username": "admin", "password": "correct horse battery"});

    let setup = client
        .post(format!("http://{}/api/v3/auth/setup", running.address))
        .header("content-type", "application/json")
        .body(credentials.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), 201);
    let plain = set_cookies(setup.headers());
    assert_eq!(plain.len(), 2, "plain HTTP: {plain:?}");
    assert!(plain[0].starts_with("droppedneedle_sid="), "{plain:?}");
    assert!(!plain[0].contains("Secure"), "plain HTTP: {plain:?}");
    // Then a marked clear of the other name, which a browser ignores over
    // plain HTTP and applies at an https address the server failed to mark.
    assert!(
        plain[1].starts_with("__Secure-droppedneedle_sid=; ")
            && plain[1].contains("Max-Age=0")
            && plain[1].contains("; Secure; "),
        "{plain:?}"
    );

    // The test client is a loopback peer, trusted by default.
    let login = client
        .post(format!("http://{}/api/v3/auth/login", running.address))
        .header("x-forwarded-proto", "https")
        .header("content-type", "application/json")
        .body(credentials.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let cookie = set_cookies(login.headers());
    assert_eq!(cookie.len(), 1, "{cookie:?}");
    assert!(
        cookie[0].starts_with("__Secure-droppedneedle_sid=") && cookie[0].contains("; Secure; "),
        "{cookie:?}"
    );
    running.shut_down().await;
}

/// Every `Set-Cookie` value of an answer, in order.
fn set_cookies(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect()
}

/// A proxy that hides HTTPS sends no `X-Forwarded-Proto`, so the server
/// takes every sign-in for plain HTTP. Once the admin states the `https`
/// address, the answer to a sign-in from a page there sets a `Secure`
/// cookie, and the answer to a sign-in from anywhere else sets the cookie
/// it always did.
///
/// First-run setup stands for the other places that set the cookie: the
/// address is stated from the host before the first boot.
async fn the_answer_to_a_login_from_a_stated_https_address_sets_a_secure_cookie() {
    const HTTPS_PAGE: &str = "https://music.test";
    const HTTP_PAGE: &str = "http://music.test:8080";
    const ADMIN: &str = r#"{"username": "admin", "password": "correct horse battery"}"#;
    let dir = scratch("stated-https");
    let config = config_in(&dir);
    stored_settings(&config)
        .save_blocking(PublicAddress {
            origins: vec![HTTPS_PAGE.to_owned()],
        })
        .unwrap();
    let (router, background) = build(config).await.unwrap();
    let running = start(router, background).await;
    let direct = format!("http://{}", running.address);
    let client = reqwest::Client::new();

    let setup = client
        .post(format!("{direct}/api/v3/auth/setup"))
        .header("origin", HTTPS_PAGE)
        .header("content-type", "application/json")
        .body(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), 201);
    let cookie = setup.headers()["set-cookie"].to_str().unwrap();
    assert!(
        cookie.starts_with("__Secure-droppedneedle_sid=") && cookie.contains("; Secure; "),
        "setup: {cookie}"
    );
    let admin = cookie.split(';').next().unwrap().to_owned();
    let state = |origins: &'static [&'static str]| {
        let save = client
            .put(format!("{direct}/api/v3/settings/public-address"))
            .header("origin", &direct)
            .header("cookie", &admin)
            .header("content-type", "application/json")
            .body(serde_json::json!({"origins": origins}).to_string());
        async move { assert_eq!(save.send().await.unwrap().status(), 200) }
    };
    let secure_from = |origin: Option<&'static str>| {
        let mut login = client
            .post(format!("{direct}/api/v3/auth/login"))
            .header("content-type", "application/json")
            .body(ADMIN);
        if let Some(origin) = origin {
            login = login.header("origin", origin);
        }
        async move {
            let login = login.send().await.unwrap();
            assert_eq!(login.status(), 200, "{origin:?}");
            let cookie = login.headers()["set-cookie"].to_str().unwrap().to_owned();
            assert!(cookie.contains("HttpOnly; SameSite=Lax"), "{cookie}");
            let secure = cookie.contains("; Secure; ");
            let name = if secure {
                "__Secure-droppedneedle_sid="
            } else {
                "droppedneedle_sid="
            };
            assert!(cookie.starts_with(name), "{cookie}");
            secure
        }
    };

    state(&[]).await;
    assert!(!secure_from(Some(HTTPS_PAGE)).await, "nothing stated");
    state(&[HTTPS_PAGE, HTTP_PAGE]).await;

    assert!(secure_from(Some(HTTPS_PAGE)).await);
    // A browser on a plain-HTTP page would throw a `Secure` cookie away, so
    // the answer never carries one there.
    assert!(!secure_from(Some(HTTP_PAGE)).await);
    assert!(!secure_from(Some("https://other.test")).await);
    assert!(!secure_from(None).await);
    running.shut_down().await;
}

/// One stop and one budget: with a loop whose turn blocks and ignores its
/// stop, a database write that holds the lane, and a stream a client keeps
/// open, the loops still hear the stop at once and the whole shutdown takes
/// one grace plus the last-writes floor, never a grace per step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_shutdown_takes_one_grace() {
    use droppedneedle_kernel::jobs::{Next, Schedule};

    let dir = scratch("shutdown");
    let mut config = config_in(&dir);
    let grace = Duration::from_secs(3);
    config.shutdown_grace = grace;
    let built = bootstrap::build_with(config, closed_outbound())
        .await
        .unwrap();
    let supervisor = built.state.jobs.supervisor().clone();
    let db = built.state.library.db.clone();

    // The senders stay on this stack, so a failing assertion unblocks both.
    let (release_tick, tick_waits) = std::sync::mpsc::channel::<()>();
    let (tick_entered, tick_running) = std::sync::mpsc::channel::<()>();
    supervisor
        .periodic_blocking(
            "test-stuck-turn",
            Schedule::new(Duration::from_secs(3600)),
            move |_ctx| {
                let _ = tick_entered.send(());
                let _ = tick_waits.recv();
                Ok(Next::Continue)
            },
        )
        .unwrap();
    let (heard_tx, heard_rx) = oneshot::channel();
    supervisor
        .one_shot("test-probe", move |ctx| async move {
            ctx.token().cancelled().await;
            let _ = heard_tx.send(Instant::now());
            Ok(())
        })
        .unwrap();
    let (release_write, write_waits) = std::sync::mpsc::channel::<()>();
    let (write_entered, write_held) = std::sync::mpsc::channel::<()>();
    let held = tokio::spawn(async move {
        db.write(Lane::Background, "test.held", move |_tx| {
            let _ = write_entered.send(());
            let _ = write_waits.recv();
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
    });
    tokio::task::spawn_blocking(move || {
        tick_running
            .recv_timeout(Duration::from_secs(10))
            .expect("the stuck turn runs");
        write_held
            .recv_timeout(Duration::from_secs(10))
            .expect("the write holds the lane");
    })
    .await
    .unwrap();

    // One chunk, then a body that never ends.
    let endless = || async {
        let first = futures_util::stream::once(async {
            Ok::<_, Infallible>(axum::body::Bytes::from_static(b"x"))
        });
        Body::from_stream(futures_util::StreamExt::chain(
            first,
            futures_util::stream::pending(),
        ))
    };
    let router = built.router.route("/endless", get(endless));
    drop(built.state);
    let running = start(router, built.background).await;
    let mut stream = reqwest::get(format!("http://{}/endless", running.address))
        .await
        .unwrap();
    assert!(stream.chunk().await.unwrap().is_some());

    let signalled = Instant::now();
    let _ = running.stop.send(());
    let heard = tokio::time::timeout(Duration::from_secs(1), heard_rx)
        .await
        .expect("loops hear the stop while the stream is still open")
        .unwrap();
    assert!(heard.duration_since(signalled) < Duration::from_secs(1));
    let stopped = tokio::time::timeout(Duration::from_secs(30), running.server)
        .await
        .expect("shutdown is bounded")
        .unwrap();
    let took = signalled.elapsed();
    assert!(stopped.outcome.is_ok(), "{:?}", stopped.outcome);
    // One grace plus the 1 s last-writes floor is about 4 s; a grace per
    // step is two graces plus the floor. The bound sits between, with room
    // for a loaded runner.
    assert!(
        took < grace * 2,
        "shutdown took {took:?}, more than one grace of {grace:?} plus the floor"
    );

    drop(release_tick);
    drop(release_write);
    let _ = tokio::time::timeout(Duration::from_secs(10), held).await;
    drop(stream);
    drop(stopped);
}

/// A listed reverse proxy (loopback is trusted by default).
const PROXY: &str = "127.0.0.1:40000";
/// Any other client.
const STRANGER: &str = "203.0.113.7:40000";

/// Answer `request` as if `peer` had sent it.
async fn answer_from(
    router: &axum::Router,
    peer: &str,
    mut request: axum::http::Request<Body>,
) -> axum::response::Response {
    let peer: SocketAddr = peer.parse().unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    router.clone().oneshot(request).await.unwrap()
}

/// The `Strict-Transport-Security` value on the answer to a GET from
/// `peer`. `forwarded_https` adds the header a TLS proxy sets.
async fn hsts_header(
    router: &axum::Router,
    peer: &str,
    forwarded_https: bool,
    uri: &str,
) -> Option<String> {
    let mut request = axum::http::Request::builder()
        .uri(uri)
        .header("host", "music.test");
    if forwarded_https {
        request = request.header("x-forwarded-proto", "https");
    }
    let response = answer_from(router, peer, request.body(Body::empty()).unwrap()).await;
    response
        .headers()
        .get("strict-transport-security")
        .map(|value| value.to_str().unwrap().to_owned())
}

/// Save the HSTS fields as the signed-in admin, through the proxy. Returns
/// the status and the `Strict-Transport-Security` value of that response.
async fn save_hsts(
    router: &axum::Router,
    cookie: &str,
    max_age: i64,
    include_subdomains: bool,
    preload: bool,
) -> (u16, Option<String>) {
    let body = serde_json::json!({
        "hibp_check": false,
        "hsts_max_age": max_age,
        "hsts_include_subdomains": include_subdomains,
        "hsts_preload": preload,
    });
    let request = axum::http::Request::builder()
        .method("PUT")
        .uri("/api/v3/settings/security")
        .header("host", "music.test")
        .header("x-forwarded-proto", "https")
        .header("sec-fetch-site", "same-origin")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = answer_from(router, PROXY, request).await;
    let header = response
        .headers()
        .get("strict-transport-security")
        .map(|value| value.to_str().unwrap().to_owned());
    (response.status().as_u16(), header)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hsts_is_sent_only_over_https_and_only_while_the_setting_is_on() {
    let dir = scratch("hsts");
    let config = config_in(&dir);
    std::fs::create_dir_all(config.static_dir.join("_app")).unwrap();
    std::fs::write(config.static_dir.join("index.html"), "<html></html>").unwrap();
    std::fs::write(config.static_dir.join("_app/app.js"), "console.log(1);").unwrap();
    let (router, background) = build(config).await.unwrap();
    let running = start(router.clone(), background).await;

    let setup = reqwest::Client::new()
        .post(format!("http://{}/api/v3/auth/setup", running.address))
        .header("content-type", "application/json")
        .body(r#"{"username": "admin", "password": "correct horse battery"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), 201);
    let cookie = setup.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();

    // An API answer, a web UI file, the SPA page, a 401, a 404 and a compat
    // path.
    let everywhere = [
        "/api/v3/auth/setup/status",
        "/_app/app.js",
        "/library",
        "/api/v3/auth/sessions",
        "/api/v3/no-such-route",
        "/subsonic/rest/ping",
    ];

    for uri in everywhere {
        assert_eq!(
            hsts_header(&router, PROXY, true, uri).await,
            None,
            "off: {uri}"
        );
    }

    let (status, _) = save_hsts(&router, &cookie, 31_536_000, false, false).await;
    assert_eq!(status, 200);
    for uri in everywhere {
        assert_eq!(
            hsts_header(&router, PROXY, true, uri).await.as_deref(),
            Some("max-age=31536000"),
            "{uri}"
        );
        assert_eq!(
            hsts_header(&router, PROXY, false, uri).await,
            None,
            "plain HTTP: {uri}"
        );
        assert_eq!(
            hsts_header(&router, STRANGER, true, uri).await,
            None,
            "forwarded scheme from an unlisted peer: {uri}"
        );
    }

    // Refused at save, so the header keeps its last good value: a negative
    // max-age, one above two years, and preload without subdomains.
    for (max_age, include_subdomains, preload) in [
        (-1, false, false),
        (63_072_001, false, false),
        (300, false, true),
    ] {
        let (status, _) = save_hsts(&router, &cookie, max_age, include_subdomains, preload).await;
        assert_eq!(status, 400, "{max_age} {include_subdomains} {preload}");
    }
    assert_eq!(
        hsts_header(&router, PROXY, true, "/library")
            .await
            .as_deref(),
        Some("max-age=31536000")
    );

    let (status, _) = save_hsts(&router, &cookie, 300, true, true).await;
    assert_eq!(status, 200);
    assert_eq!(
        hsts_header(&router, PROXY, true, "/library")
            .await
            .as_deref(),
        Some("max-age=300; includeSubDomains; preload")
    );

    // The save that turns it off is itself answered without the header.
    assert_eq!(
        save_hsts(&router, &cookie, 0, false, false).await,
        (200, None)
    );
    for uri in everywhere {
        assert_eq!(
            hsts_header(&router, PROXY, true, uri).await,
            None,
            "off again: {uri}"
        );
    }
    // A live clone would hold shutdown for its whole grace period.
    drop(router);
    running.shut_down().await;
}

/// The two content-security headers on the answer to a GET: the enforced
/// policy and the report-only one.
async fn policies(router: &axum::Router, uri: &str) -> (Option<String>, Option<String>) {
    let request = axum::http::Request::builder()
        .uri(uri)
        .header("host", "music.test")
        .body(Body::empty())
        .unwrap();
    let response = answer_from(router, STRANGER, request).await;
    assert_eq!(
        response.headers()["x-content-type-options"],
        "nosniff",
        "{uri}"
    );
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    (
        header("content-security-policy"),
        header("content-security-policy-report-only"),
    )
}

/// A web UI build whose page holds one inline script.
fn web_ui_in(config: &AppConfig) {
    std::fs::create_dir_all(&config.static_dir).unwrap();
    std::fs::write(
        config.static_dir.join("index.html"),
        "<div><script>boot()</script></div>",
    )
    .unwrap();
}

/// The Security settings choose how the page's policy is sent and who may
/// frame the app, from the next request on. What goes into the policy is an
/// origin and nothing else: text that could add a source or a directive is
/// refused at save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_policy_follows_the_saved_mode_and_framing_list() {
    const PAGE: &str = "/library";
    const API: &str = "/api/v3/auth/setup/status";
    const BARE: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";
    // sha256 of `boot()`.
    const BOOT: &str = "'sha256-MeZS89WlF0u+o0hCvHTBt4q1WHU+U+sJKgbdRUc36mY='";
    let dir = scratch("page-policy");
    let config = config_in(&dir);
    web_ui_in(&config);
    let (router, background) = build(config).await.unwrap();
    let running = start(router.clone(), background).await;
    let cookie = admin_cookie(running.address).await;
    let save = |body: serde_json::Value| {
        save_as_browser(
            &router,
            STRANGER,
            &cookie,
            "http://music.test",
            &[],
            ("security", body),
        )
    };
    let framing = |policy: &str| {
        let (_, sources) = policy.rsplit_once("frame-ancestors ").unwrap();
        sources.to_owned()
    };

    // As installed: enforced, and nobody may frame the app.
    let (enforced, reported) = policies(&router, PAGE).await;
    let enforced = enforced.expect("the page enforces");
    assert_eq!(reported, None);
    assert!(enforced.contains(BOOT), "{enforced}");
    assert_eq!(framing(&enforced), "'none'");
    assert_eq!(policies(&router, API).await, (Some(BARE.to_owned()), None));
    // What a browser that has the page cached asks: the status, and the
    // tag it would cache next.
    let revalidate = |etag: String| async {
        let request = axum::http::Request::builder()
            .uri(PAGE)
            .header("host", "music.test")
            .header("if-none-match", etag)
            .body(Body::empty())
            .unwrap();
        let response = answer_from(&router, STRANGER, request).await;
        let etag = response.headers()["etag"].to_str().unwrap().to_owned();
        (response.status().as_u16(), etag)
    };
    let (code, cached_installed) = revalidate("\"none\"".to_owned()).await;
    assert_eq!(code, 200);
    assert_eq!(revalidate(cached_installed.clone()).await.0, 304);

    let (code, body) = save(serde_json::json!({
        "hibp_check": false,
        "content_security_policy": "enforce",
        "frame_ancestors": ["HTTPS://Home.Example.com:443/", "http://192.168.1.5:7575"],
    }))
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        body["frame_ancestors"],
        serde_json::json!(["https://home.example.com", "http://192.168.1.5:7575"])
    );
    let (enforced, reported) = policies(&router, PAGE).await;
    let enforced = enforced.expect("the page enforces");
    assert_eq!(reported, None);
    assert!(enforced.contains(BOOT), "{enforced}");
    assert_eq!(
        framing(&enforced),
        "https://home.example.com http://192.168.1.5:7575"
    );
    // A browser keeps a cached page's headers that a 304 leaves out, so the
    // page it cached under the old settings is sent again in full.
    let (code, cached_enforcing) = revalidate(cached_installed.clone()).await;
    assert_eq!(code, 200);
    assert_ne!(cached_enforcing, cached_installed);
    assert_eq!(revalidate(cached_enforcing.clone()).await.0, 304);
    // Only the page can be framed: every other answer still refuses.
    assert_eq!(policies(&router, API).await, (Some(BARE.to_owned()), None));

    // Refused, with the field named, and the policy keeps its last value.
    for bad in [
        "https://home.example.com/dash",
        "https://home.example.com;script-src",
        "https://home.example.com; script-src *",
        "https://home.example.com,evil.test",
        "https://*.example.com",
        "https://%2A.example.com",
        "https://'self'",
        "*",
        "'self'",
        "http://[::1]:7575",
    ] {
        let (code, body) = save(serde_json::json!({
            "hibp_check": false,
            "content_security_policy": "enforce",
            "frame_ancestors": [bad],
        }))
        .await;
        assert_eq!(code, 400, "{bad}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("Frame ancestors: "), "{bad}: {message}");
        assert_eq!(body["error"]["details"]["field"], "frame_ancestors");
    }
    let (code, _) = save(serde_json::json!({
        "hibp_check": false,
        "content_security_policy": "loud",
    }))
    .await;
    assert!((400..500).contains(&code), "{code}");
    assert_eq!(policies(&router, PAGE).await, (Some(enforced), None));

    let (code, body) = save(serde_json::json!({
        "hibp_check": false,
        "content_security_policy": "off",
        "frame_ancestors": ["https://home.example.com"],
    }))
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(policies(&router, PAGE).await, (None, None));
    assert_eq!(policies(&router, API).await, (None, None));
    assert_eq!(revalidate(cached_enforcing).await.0, 200);

    // A save that leaves both out puts them back as installed.
    let (code, body) = save(serde_json::json!({"hibp_check": false})).await;
    assert_eq!(code, 200, "{body}");
    let (enforced, reported) = policies(&router, PAGE).await;
    assert_eq!(reported, None);
    assert_eq!(framing(&enforced.expect("the page enforces")), "'none'");

    drop(router);
    running.shut_down().await;
}

/// What an admin sets from the host with the server stopped, the page
/// policy's mode or the public address, is refused while a server runs and
/// served from the next boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_commands_take_effect_at_the_next_boot() {
    the_policy_mode_set_from_the_host_is_served_at_the_next_boot().await;
    public_address_set_from_the_host_is_honoured_at_the_next_boot().await;
}

/// An admin whose browser shows a blank page under the policy changes its
/// mode from the host, with the server stopped.
async fn the_policy_mode_set_from_the_host_is_served_at_the_next_boot() {
    use droppedneedle_kernel::runtime_config::sections::ContentSecurityPolicyMode as Mode;
    use droppedneedle_tool::tooling::host_settings::{
        HostSettingsError, set_content_security_policy,
    };

    let dir = scratch("page-policy-host");
    let config = config_in(&dir);
    web_ui_in(&config);
    let dirs = droppedneedle::bootstrap::data_dirs::DataDirs::from_config(&config);
    let revision = || stored_settings(&config).revision(SecuritySettings::KEY);
    let before = revision();

    let (router, background) = build(config.clone()).await.unwrap();
    let running = start(router.clone(), background).await;
    let (enforced, reported) = policies(&router, "/").await;
    assert!(enforced.unwrap().contains("script-src") && reported.is_none());
    // A running server holds the settings: refused, nothing written.
    assert!(matches!(
        set_content_security_policy(&dirs, Mode::Off).await,
        Err(HostSettingsError::ServerRunning(_))
    ));
    drop(router);
    running.shut_down().await;
    assert_eq!(revision(), before);

    // Only that field changes. Reported, except who may frame the page and
    // where its frames go, which stay enforced.
    assert_eq!(
        set_content_security_policy(&dirs, Mode::ReportOnly)
            .await
            .unwrap(),
        Mode::ReportOnly
    );
    let stored: SecuritySettings = stored_settings(&config).get().unwrap();
    assert_eq!(
        stored,
        SecuritySettings {
            hibp_check: false,
            content_security_policy: Mode::ReportOnly,
            ..SecuritySettings::default()
        }
    );
    let (router, background) = build(config.clone()).await.unwrap();
    let running = start(router.clone(), background).await;
    let (enforced, reported) = policies(&router, "/").await;
    assert!(reported.unwrap().contains("script-src"));
    assert_eq!(
        enforced.as_deref(),
        Some("frame-src 'self' https://www.youtube.com; frame-ancestors 'none'")
    );
    drop(router);
    running.shut_down().await;

    assert_eq!(
        set_content_security_policy(&dirs, Mode::Off).await.unwrap(),
        Mode::Off
    );
    let (router, background) = build(config).await.unwrap();
    let running = start(router.clone(), background).await;
    assert_eq!(policies(&router, "/").await, (None, None));
    drop(router);
    running.shut_down().await;
}

/// Set up the admin over TCP and return the session cookie.
async fn admin_cookie(address: SocketAddr) -> String {
    let setup = reqwest::Client::new()
        .post(format!("http://{address}/api/v3/auth/setup"))
        .header("content-type", "application/json")
        .body(r#"{"username": "admin", "password": "correct horse battery"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), 201);
    let cookie = setup.headers()["set-cookie"].to_str().unwrap();
    cookie.split(';').next().unwrap().to_owned()
}

/// A settings save by the signed-in admin as a browser with no
/// `Sec-Fetch-Site` sends it: to `Host: music.test`, from a page at
/// `origin`, with any `extra` headers. Returns the status and the body.
async fn save_as_browser(
    router: &axum::Router,
    peer: &str,
    cookie: &str,
    origin: &str,
    extra: &[(&str, &str)],
    (path, body): (&str, serde_json::Value),
) -> (u16, serde_json::Value) {
    let mut request = axum::http::Request::builder()
        .method("PUT")
        .uri(format!("/api/v3/settings/{path}"))
        .header("host", "music.test")
        .header("origin", origin)
        .header("cookie", cookie)
        .header("content-type", "application/json");
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_string())).unwrap();
    let response = answer_from(router, peer, request).await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// An unrelated save, standing in for every write the web UI makes.
fn any_save() -> (&'static str, serde_json::Value) {
    ("security", serde_json::json!({"hibp_check": false}))
}

fn public_address(origins: &[&str]) -> (&'static str, serde_json::Value) {
    ("public-address", serde_json::json!({"origins": origins}))
}

/// A proxy drops the port from `Host`: the browser is on
/// `http://music.test:8080` and the server sees itself at
/// `http://music.test`. Every save is refused until the admin states the
/// address, and nothing but that saved address widens the check. A stored
/// section that states no address reads as none, never as an empty list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_stated_public_address_widens_the_origin_check() {
    const PAGE: &str = "http://music.test:8080";
    const OTHER_APP: &str = "http://music.test:8096";
    a_stored_public_address_without_origins_is_unreadable_not_empty();
    let dir = scratch("public-address");
    let (router, background) = build(config_in(&dir)).await.unwrap();
    let running = start(router.clone(), background).await;
    let cookie = admin_cookie(running.address).await;
    let save = |peer: &'static str,
                origin: &'static str,
                extra: &'static [(&'static str, &'static str)],
                what: (&'static str, serde_json::Value)| {
        let (router, cookie) = (router.clone(), cookie.clone());
        async move { save_as_browser(&router, peer, &cookie, origin, extra, what).await }
    };
    let status = |peer, origin, extra| {
        let saved = save(peer, origin, extra, any_save());
        async move { saved.await.0 }
    };

    assert_eq!(status(PROXY, PAGE, &[]).await, 403);

    // Refused from the page it would allow: the admin opens the app at the
    // address the server works out, and saves it there.
    let stated = public_address(&["HTTP://Music.Test:8080/"]);
    assert_eq!(save(PROXY, PAGE, &[], stated.clone()).await.0, 403);
    let (code, body) = save(PROXY, "http://music.test", &[], stated).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["origins"], serde_json::json!([PAGE]));

    assert_eq!(status(PROXY, PAGE, &[]).await, 200);
    assert_eq!(status(PROXY, "http://music.test", &[]).await, 200);
    // Another app on the same host, another scheme, a look-alike host.
    assert_eq!(status(PROXY, OTHER_APP, &[]).await, 403);
    assert_eq!(status(PROXY, "https://music.test:8080", &[]).await, 403);
    assert_eq!(
        status(PROXY, "http://music.test.evil.test:8080", &[]).await,
        403
    );
    // Forwarded headers from a peer that is not a trusted proxy change
    // nothing, and neither does a `Sec-Fetch-Site` short of same-origin.
    let forged: &[(&str, &str)] = &[
        ("x-forwarded-host", "music.test:8096"),
        ("x-forwarded-proto", "https"),
        ("sec-fetch-site", "same-site"),
    ];
    assert_eq!(status(STRANGER, OTHER_APP, forged).await, 403);
    assert_eq!(
        status(STRANGER, "https://music.test:8096", forged).await,
        403
    );
    assert_eq!(status(STRANGER, PAGE, forged).await, 200);

    // A bad entry is refused by name, under the field's name in words and
    // never the section key, and the list stays as it was. The unrelated
    // saves above did not clear it either.
    let (code, body) = save(
        PROXY,
        PAGE,
        &[],
        public_address(&[OTHER_APP, "https://music.test/music"]),
    )
    .await;
    assert_eq!(code, 400, "{body}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("\"https://music.test/music\"") && message.contains("base path"),
        "{body}"
    );
    assert!(
        message.starts_with("Origins: ") && !message.contains("public_address"),
        "{body}"
    );
    assert_eq!(body["error"]["details"]["field"], "origins", "{body}");
    assert_eq!(status(PROXY, OTHER_APP, &[]).await, 403);
    assert_eq!(status(PROXY, PAGE, &[]).await, 200);

    // A wildcard is refused however it is spelt, and a body without
    // `origins` is a mistake, never a request to clear the list.
    let spelt_out = public_address(&["https://%2A.music.test"]);
    let (code, body) = save(PROXY, PAGE, &[], spelt_out).await;
    assert_eq!(code, 400, "{body}");
    for body in [
        serde_json::json!({}),
        serde_json::json!({"origin": [OTHER_APP]}),
    ] {
        let (code, body) = save(PROXY, PAGE, &[], ("public-address", body)).await;
        assert_eq!(code, 400, "{body}");
        assert_eq!(body["error"]["code"], "INVALID_INPUT", "{body}");
        let message = body["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("origins"), "{body}");
        assert_eq!(status(PROXY, PAGE, &[]).await, 200, "the list was emptied");
    }

    // Cleared from the stated page itself, which is then refused again.
    let (code, body) = save(PROXY, PAGE, &[], public_address(&[])).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["origins"], serde_json::json!([]));
    assert_eq!(status(PROXY, PAGE, &[]).await, 403);
    assert_eq!(status(PROXY, "http://music.test", &[]).await, 200);

    drop(router);
    running.shut_down().await;
}

/// Settings with no public address section, or `null` in its place, state
/// no address. A section without `origins` is unreadable, never an empty
/// list: a save cannot write one, so it is a hand edit.
fn a_stored_public_address_without_origins_is_unreadable_not_empty() {
    let dir = scratch("public-address-stored");
    let config = config_in(&dir);
    let read = |section: Option<serde_json::Value>| {
        let db = rusqlite::Connection::open(&config.library_db_path).unwrap();
        match section {
            Some(section) => db
                .execute(
                    "INSERT INTO config_sections (key, value_json, revision, updated_at) \
                     VALUES ('public_address', ?1, 1, 1) \
                     ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json",
                    [section.to_string()],
                )
                .unwrap(),
            None => db
                .execute(
                    "DELETE FROM config_sections WHERE key = 'public_address'",
                    [],
                )
                .unwrap(),
        };
        drop(db);
        stored_settings(&config).get::<PublicAddress>()
    };
    assert_eq!(read(None).unwrap(), PublicAddress::default());
    assert_eq!(
        read(Some(serde_json::Value::Null)).unwrap(),
        PublicAddress::default()
    );
    assert!(read(Some(serde_json::json!({}))).is_err());
    let kept = read(Some(serde_json::json!({"origins": ["https://music.test"]})));
    assert_eq!(kept.unwrap().origins, ["https://music.test"]);
}

/// An admin who can only reach the app through the proxy states the address
/// from the host, with the server stopped.
async fn public_address_set_from_the_host_is_honoured_at_the_next_boot() {
    use droppedneedle_tool::tooling::host_settings::{
        HostSettingsError, public_address as stored, set_public_address,
    };
    const PAGE: &str = "https://music.test";
    let dir = scratch("public-address-host");
    let config = config_in(&dir);
    let dirs = droppedneedle::bootstrap::data_dirs::DataDirs::from_config(&config);
    let revision = || stored_settings(&config).revision(PublicAddress::KEY);
    let typed = || vec!["HTTPS://Music.Test:443/".to_owned()];

    let (router, background) = build(config.clone()).await.unwrap();
    let running = start(router.clone(), background).await;
    let cookie = admin_cookie(running.address).await;
    let (code, _) = save_as_browser(&router, PROXY, &cookie, PAGE, &[], any_save()).await;
    assert_eq!(code, 403);
    // A running server holds the settings: refused, nothing read or
    // written.
    assert!(matches!(
        set_public_address(&dirs, typed()).await,
        Err(HostSettingsError::ServerRunning(_))
    ));
    assert!(matches!(
        stored(&dirs).await,
        Err(HostSettingsError::ServerRunning(_))
    ));
    drop(router);
    running.shut_down().await;
    assert_eq!(revision(), 0);
    let_go(&config).await;

    let refused = set_public_address(&dirs, vec!["https://music.test/music".to_owned()])
        .await
        .expect_err("a path is refused");
    assert!(
        matches!(refused, HostSettingsError::Refused(_))
            && refused.to_string().contains("\"https://music.test/music\""),
        "{refused}"
    );
    assert_eq!(revision(), 0);
    assert_eq!(stored(&dirs).await.unwrap(), Vec::<String>::new());

    assert_eq!(set_public_address(&dirs, typed()).await.unwrap(), [PAGE]);
    assert_eq!(stored(&dirs).await.unwrap(), [PAGE]);

    let (router, background) = build(config.clone()).await.unwrap();
    let running = start(router.clone(), background).await;
    let (code, body) = save_as_browser(&router, PROXY, &cookie, PAGE, &[], any_save()).await;
    assert_eq!(code, 200, "{body}");
    let (code, _) = save_as_browser(
        &router,
        PROXY,
        &cookie,
        "https://music.test:8443",
        &[],
        any_save(),
    )
    .await;
    assert_eq!(code, 403);
    drop(router);
    running.shut_down().await;
    let_go(&config).await;

    assert_eq!(
        set_public_address(&dirs, Vec::new()).await.unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(stored(&dirs).await.unwrap(), Vec::<String>::new());
}

/// On an instance this version has not started yet, a host command copies
/// the old `config.json` in before it saves, as the first start would: the
/// saved field and every other section of the file are there at the next
/// boot. Saving first would otherwise leave the file unread for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_command_before_the_first_start_copies_config_json_in_first() {
    use droppedneedle_kernel::runtime_config::sections::{
        ContentSecurityPolicyMode as Mode, UserPreferences,
    };
    use droppedneedle_tool::tooling::host_settings::set_content_security_policy;

    let dir = scratch("host-before-first-start");
    let config = AppConfig::with_root(0, &dir);
    std::fs::create_dir_all(config.config_dir()).unwrap();
    std::fs::create_dir_all(&config.cache_dir).unwrap();
    crate::common::migrated_db(&config.library_db_path);
    Crypto::load_or_generate(&config.config_dir()).unwrap();
    std::fs::write(
        config.config_dir().join("config.json"),
        serde_json::json!({
            "security_settings": {"hibp_check": false},
            "user_preferences": {"primary_types": ["album"]},
        })
        .to_string(),
    )
    .unwrap();
    let dirs = droppedneedle::bootstrap::data_dirs::DataDirs::from_config(&config);

    assert_eq!(
        set_content_security_policy(&dirs, Mode::Off).await.unwrap(),
        Mode::Off
    );

    let (router, background) = build_after_host_command(&config).await;
    let running = start(router.clone(), background).await;
    assert_eq!(policies(&router, "/").await, (None, None));
    drop(router);
    running.shut_down().await;
    let settings = stored_settings(&config);
    let security: SecuritySettings = settings.get().unwrap();
    assert!(!security.hibp_check);
    assert_eq!(security.content_security_policy, Mode::Off);
    let preferences: UserPreferences = settings.get().unwrap();
    assert_eq!(preferences.primary_types, ["album"]);
}

async fn set_up(address: SocketAddr) -> reqwest::StatusCode {
    reqwest::Client::new()
        .post(format!("http://{address}/api/v3/auth/setup"))
        .header("content-type", "application/json")
        .body(r#"{"username": "admin", "password": "correct horse battery"}"#)
        .send()
        .await
        .unwrap()
        .status()
}

/// The graph reaches an outside service where `Outbound` says: with breach
/// screening on, setup asks the listener standing in for the breach check.
/// With nothing listening at any address the server still sets up and
/// answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outside_calls_go_where_outbound_points() {
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = hits.clone();
    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", provider.local_addr().unwrap());
    let stand_in = tokio::spawn(async move {
        let record = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            seen.lock().unwrap().push(uri.path().to_owned());
            async { "" }
        });
        axum::serve(provider, record).await
    });

    let dir = scratch("outbound");
    let bootstrap::Built {
        router, background, ..
    } = bootstrap::build_with(AppConfig::with_root(0, &dir), outbound_at(&origin))
        .await
        .unwrap();
    let running = start(router, background).await;
    assert_eq!(set_up(running.address).await, 201);
    let hits = hits.lock().unwrap().clone();
    assert!(
        hits.iter().any(|path| path.starts_with("/pwned/range/")),
        "{hits:?}"
    );
    running.shut_down().await;
    stand_in.abort();

    // Nothing listens anywhere.
    let dir = scratch("outbound-closed");
    let bootstrap::Built {
        router, background, ..
    } = bootstrap::build_with(AppConfig::with_root(0, &dir), closed_outbound())
        .await
        .unwrap();
    let running = start(router, background).await;
    assert_eq!(set_up(running.address).await, 201);
    let health = reqwest::get(format!("http://{}/health", running.address))
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
    running.shut_down().await;
}
