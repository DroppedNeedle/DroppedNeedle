//! Tooling CLI tests: every `droppedneedle-tool` subcommand runs
//! as the real binary, plus the in-place upgrade's failure and recovery
//! paths, the offline restore guards, and the dev-only covers-debug gate.
//!
//! Nothing here touches the network; every database is a scratch file.

use crate::common::Probe;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use droppedneedle::bootstrap::data_dirs;
use droppedneedle::bootstrap::upgrade_progress::{
    Code, Event, Finished, FoundLayout, Line, Outcome, StepId, V2Files,
};
use droppedneedle_tool::export::scratch::{ScratchFolder, UNLOCKED_PREFIX};
use droppedneedle_tool::tooling::upgrade::{self, CHECK_SCRATCH_PREFIX};

use crate::common;

/// Take the shared server lock, retrying `DataLockError::Held` up to
/// [`common::PATIENCE`]: a sibling test's `fork()` before `exec()` can
/// briefly duplicate an `O_CLOEXEC` lock fd while an in-process run just
/// dropped its exclusive lock.
fn shared_lock(db_path: &Path) -> droppedneedle_kernel::db::datalock::DataLock {
    use droppedneedle_kernel::db::datalock::{DataLock, DataLockError};
    let deadline = std::time::Instant::now() + common::PATIENCE;
    loop {
        match DataLock::shared(db_path) {
            Ok(lock) => return lock,
            Err(DataLockError::Held { .. }) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(error) => panic!("server lock: {error}"),
        }
    }
}

/// Scratch directory, removed when the test ends.
/// The settings stored in the database at `db`, key by key; empty when it
/// holds none (or does not exist).
fn settings_in(db: &Path) -> serde_json::Map<String, serde_json::Value> {
    let Ok(connection) =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return serde_json::Map::new();
    };
    let Ok(mut statement) = connection.prepare("SELECT key, value_json FROM config_sections")
    else {
        return serde_json::Map::new();
    };
    statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("settings rows read")
        .map(|row| {
            let (key, text) = row.expect("settings row reads");
            (key, serde_json::from_str(&text).expect("a row is JSON"))
        })
        .collect()
}

pub(crate) fn scratch_dir(tag: &str) -> crate::common::ScratchDir {
    crate::common::ScratchDir::new(tag)
}

/// The compiled tool binary under test: the runner's variable when set
/// (nextest, `cargo test`), else the path Cargo compiled in. Not a path
/// beside the test executable: Rust 1.100's build-dir layout moved test
/// executables out of `target/<profile>/deps`.
#[allow(clippy::disallowed_methods)] // Reads Cargo/nextest binary path env vars for CLI integration tests.
pub(crate) fn tool() -> PathBuf {
    // `option_env!` avoids failing compilation under POSIX `/bin/sh` rustc
    // wrappers that strip hyphenated env vars; `cargo test` and `nextest`
    // still set them at runtime.
    std::env::var_os("NEXTEST_BIN_EXE_droppedneedle-tool")
        .or_else(|| std::env::var_os("CARGO_BIN_EXE_droppedneedle-tool"))
        .map(PathBuf::from)
        .or_else(|| option_env!("CARGO_BIN_EXE_droppedneedle-tool").map(PathBuf::from))
        .expect("droppedneedle-tool binary path not set; run under cargo test or nextest")
}

fn passphrase_file(dir: &std::path::Path, passphrase: &str) -> PathBuf {
    let path = dir.join("passphrase.txt");
    std::fs::write(&path, passphrase).expect("passphrase file writes");
    path
}

/// A repaired (orphan-free) export file plus its fixture, via the library.
fn repaired_export(
    root: &std::path::Path,
) -> (
    droppedneedle_tool::test_support::fixture::V2Fixture,
    PathBuf,
) {
    let fixture = droppedneedle_tool::test_support::fixture::build_v2_fixture(&root.join("v2"))
        .expect("fixture builds");
    droppedneedle_tool::test_support::fixture::delete_orphan_rows(
        &fixture.root.join("cache").join("library.db"),
    )
    .expect("repair runs");
    let request = droppedneedle_tool::export::ExportRequest {
        v2: droppedneedle_tool::export::v2dir::V2Dirs::under_root(&fixture.root),
        db_path: None,
        passphrase: droppedneedle_kernel::runtime_config::Secret::new("operator-passphrase"),
        exported_at: None,
        v2_commit: None,
    };
    let path = root.join("export.json");
    droppedneedle_tool::export::export_v2_to_file(&request, &path).expect("export writes");
    (fixture, path)
}

#[test]
fn export_writes_then_refuses_a_keyless_instance() {
    let root = scratch_dir("export");
    let fixture = droppedneedle_tool::test_support::fixture::build_v2_fixture(&root.join("v2"))
        .expect("fixture builds");
    let out = root.join("out.json");

    // Passphrase over stdin: the happy path writes exactly one file.
    let mut child = Command::new(tool())
        .args(["export", "--v2-root"])
        .arg(&fixture.root)
        .args(["--out"])
        .arg(&out)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("tool spawns");
    use std::io::Write as _;
    child
        .stdin
        .as_mut()
        .expect("stdin pipes")
        .write_all(b"operator-passphrase\n")
        .expect("passphrase writes");
    let status = child.wait_with_output().expect("tool runs");
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(out.is_file());

    // Without the v2 key file the exporter refuses and writes nothing.
    std::fs::remove_file(fixture.root.join("config").join(".env")).expect("key removed");
    let missing = root.join("missing.json");
    let pass = passphrase_file(&root, "operator-passphrase");
    let status = Command::new(tool())
        .args(["export", "--v2-root"])
        .arg(&fixture.root)
        .args(["--out"])
        .arg(&missing)
        .args(["--passphrase-file"])
        .arg(&pass)
        .output()
        .expect("tool runs");
    assert!(!status.status.success());
    assert!(
        String::from_utf8_lossy(&status.stderr).contains("V2_KEY_NOT_FOUND"),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(!missing.exists());
}

#[test]
fn validate_accepts_rejects_and_cross_checks() {
    let root = scratch_dir("validate");
    let (fixture, clean) = repaired_export(&root);
    let text = std::fs::read_to_string(&clean).expect("export reads");

    let status = Command::new(tool())
        .args(["validate"])
        .arg(&clean)
        .output()
        .expect("tool runs");
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    // Settings left behind print by name, among the counted tables.
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(
        stdout.contains("\n  library_sync_settings (older"),
        "stdout: {stdout}"
    );

    // A bumped version fails closed.
    let bad_version = root.join("bad-version.json");
    std::fs::write(
        &bad_version,
        text.replace("\"format_version\": 2", "\"format_version\": 99"),
    )
    .expect("mutant writes");
    let status = Command::new(tool())
        .args(["validate"])
        .arg(&bad_version)
        .output()
        .expect("tool runs");
    assert!(!status.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        combined.contains("UNSUPPORTED_FORMAT_VERSION"),
        "output: {combined}"
    );

    // A dropped section in the file is an error.
    let mut value: serde_json::Value = serde_json::from_str(&text).expect("json parses");
    value
        .get_mut("settings")
        .expect("settings present")
        .as_object_mut()
        .expect("settings object")
        .insert(
            "library_sync_settings".to_owned(),
            serde_json::json!({"sync_frequency": "6hr"}),
        );
    let dropped = root.join("dropped.json");
    std::fs::write(
        &dropped,
        serde_json::to_string_pretty(&value).expect("json renders"),
    )
    .expect("mutant writes");
    let status = Command::new(tool())
        .args(["validate"])
        .arg(&dropped)
        .output()
        .expect("tool runs");
    assert!(!status.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(combined.contains("DROPPED_SECTION"), "output: {combined}");

    // With the passphrase, the digest check runs first: the clean file
    // passes and the modified one fails it.
    let pass = passphrase_file(&root, "operator-passphrase");
    for (file, ok) in [(&clean, true), (&dropped, false)] {
        let status = Command::new(tool())
            .args(["validate"])
            .arg(file)
            .args(["--passphrase-file"])
            .arg(&pass)
            .output()
            .expect("tool runs");
        let stderr = String::from_utf8_lossy(&status.stderr);
        assert_eq!(status.status.success(), ok, "stderr: {stderr}");
        assert_eq!(
            stderr.contains("CHECKSUM_MISMATCH"),
            !ok,
            "stderr: {stderr}"
        );
    }

    // The optional --v2-root cross-check catches an instance mismatch.
    let other = droppedneedle_tool::test_support::fixture::build_v2_fixture(&root.join("other-v2"))
        .expect("second fixture builds");
    let status = Command::new(tool())
        .args(["validate"])
        .arg(&clean)
        .args(["--v2-root"])
        .arg(&other.root)
        .output()
        .expect("tool runs");
    assert!(!status.status.success());
    assert!(
        String::from_utf8_lossy(&status.stderr).contains("INSTANCE_MISMATCH"),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    // The root the file was exported from passes the cross-check.
    let status = Command::new(tool())
        .args(["validate"])
        .arg(&clean)
        .args(["--v2-root"])
        .arg(&fixture.root)
        .output()
        .expect("tool runs");
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

/// Run `verb` (import or dry-run) on `export` into `db`, the passphrase read
/// from `passphrase`: a file's path, or stdin when it is `None`, where
/// `stdin` is what the tool reads.
fn import_verb(
    verb: &str,
    export: &Path,
    db: &Path,
    config_dir: &Path,
    passphrase: Option<&Path>,
    stdin: Option<&[u8]>,
) -> std::process::Output {
    let mut command = Command::new(tool());
    command
        .args([verb, "--file"])
        .arg(export)
        .args(["--db"])
        .arg(db)
        .args(["--config-dir"])
        .arg(config_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(file) = passphrase {
        command.args(["--passphrase-file"]).arg(file);
    }
    match stdin {
        Some(bytes) => {
            let mut child = command.stdin(Stdio::piped()).spawn().expect("tool spawns");
            use std::io::Write as _;
            child
                .stdin
                .as_mut()
                .expect("stdin pipes")
                .write_all(bytes)
                .expect("passphrase writes");
            child.wait_with_output().expect("tool runs")
        }
        None => command.stdin(Stdio::null()).output().expect("tool runs"),
    }
}

/// The exit code in the one JSON report a run prints.
fn report_code(output: &std::process::Output) -> String {
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON report on stdout");
    report
        .get("exit")
        .and_then(|exit| exit.get("code"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A dry run and an import through the binary agree, the dry run reading
/// the passphrase from a file and the import from stdin.
#[test]
fn import_and_dry_run_match_through_the_binary() {
    let root = scratch_dir("import");
    let (_fixture, export) = repaired_export(&root);
    let pass = passphrase_file(&root, "operator-passphrase");
    let db = root.join("v3.db");
    let config_dir = root.join("config");
    std::fs::create_dir_all(&config_dir).expect("config dir");

    let dry = import_verb(
        "dry-run",
        &export,
        &db,
        &config_dir,
        Some(pass.as_path()),
        None,
    );
    assert!(
        dry.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_report: serde_json::Value =
        serde_json::from_slice(&dry.stdout).expect("dry-run prints one JSON object");
    assert_eq!(
        dry_report.get("dry_run"),
        Some(&serde_json::Value::Bool(true))
    );
    let code = report_code(&dry);
    assert!(
        code == "OK" || code == "OK_WITH_DROPS",
        "dry-run report: {code}"
    );

    let real = import_verb(
        "import",
        &export,
        &db,
        &config_dir,
        None,
        Some(b"operator-passphrase\n".as_slice()),
    );
    assert!(
        real.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&real.stdout).expect("import prints one JSON object");
    assert_eq!(report.get("dry_run"), Some(&serde_json::Value::Bool(false)));
    let code = report_code(&real);
    assert!(
        code == "OK" || code == "OK_WITH_DROPS",
        "import report: {code}"
    );
    assert_eq!(
        report.get("entities"),
        dry_report.get("entities"),
        "dry-run parity"
    );
    assert!(
        !settings_in(&db).is_empty(),
        "real import writes the v3 settings"
    );
    assert!(!config_dir.join("config.json").exists());
}

/// A wrong passphrase file, an empty one and a closed stdin each fail the
/// envelope check, print the one report and write nothing.
#[test]
fn a_bad_passphrase_fails_closed_through_the_binary() {
    let root = scratch_dir("bad-passphrase");
    let (_fixture, export) = repaired_export(&root);
    let wrong = root.join("wrong-passphrase.txt");
    std::fs::write(&wrong, "wrong-passphrase").expect("passphrase file writes");
    let empty = root.join("empty-passphrase.txt");
    std::fs::write(&empty, "").expect("passphrase file writes");

    for (label, tag, verb, passphrase) in [
        (
            "wrong passphrase file",
            "wrong",
            "import",
            Some(wrong.as_path()),
        ),
        (
            "empty passphrase file",
            "empty",
            "import",
            Some(empty.as_path()),
        ),
        // Closed stdin reads as empty and fails the same way.
        ("closed stdin", "stdin", "dry-run", None),
    ] {
        let db = root.join(tag).join("v3.db");
        let config_dir = root.join(tag).join("config");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let status = import_verb(verb, &export, &db, &config_dir, passphrase, None);
        assert!(!status.status.success(), "case: {label}");
        assert_eq!(
            report_code(&status),
            "ENVELOPE_AUTH_FAILED",
            "case: {label}: failure still prints one report"
        );
        assert!(settings_in(&db).is_empty(), "case: {label}: zero writes");
    }
}

/// The import refuses a database another writer holds, and one a running
/// server holds, before it opens the database at all.
#[test]
fn import_refuses_a_held_database() {
    let root = scratch_dir("held-db");
    let (_fixture, export) = repaired_export(&root);
    let pass = passphrase_file(&root, "operator-passphrase");

    // Another writer holds the database for the duration of the CLI run.
    let case = "SQLite write lock";
    let config_dir = root.join("locked").join("config");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    let db = root.join("locked").join("v3.db");
    droppedneedle_kernel::db::migrate_file(&db, &droppedneedle_kernel::schema::CHAIN)
        .expect("schema migrates");
    let held = rusqlite::Connection::open(&db).expect("lock connection opens");
    held.execute_batch("BEGIN IMMEDIATE")
        .expect("write lock taken");
    let status = import_verb(
        "import",
        &export,
        &db,
        &config_dir,
        Some(pass.as_path()),
        None,
    );
    drop(held);
    assert!(!status.status.success(), "case: {case}");
    assert!(
        status.stdout.is_empty(),
        "case: {case}: a pre-pipeline refusal prints no report"
    );
    assert!(
        !String::from_utf8_lossy(&status.stderr).is_empty(),
        "case: {case}"
    );

    // A running server holds the data lock; the import refuses before it
    // opens the database at all.
    let case = "server data lock";
    let config_dir = root.join("served").join("config");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    let db = root.join("served").join("v3.db");
    let _server = shared_lock(&db);
    let status = import_verb(
        "import",
        &export,
        &db,
        &config_dir,
        Some(pass.as_path()),
        None,
    );
    assert!(!status.status.success(), "case: {case}");
    assert!(
        String::from_utf8_lossy(&status.stderr).contains("stop the server"),
        "case: {case}: stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(!db.exists(), "case: {case}: the database was never opened");
}

/// Run the tool against the data directory under `root` the way a
/// container does: no path flags, only the environment the server reads.
fn tool_in(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(tool())
        .args(args)
        .env_clear()
        .env("ROOT_APP_DIR", root)
        .output()
        .expect("tool runs")
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Every stdout line of a `--progress json` run, each parsed as the line
/// type the server reads.
fn json_lines(output: &std::process::Output) -> Vec<Line> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{line:?} is not a progress line: {error}"))
        })
        .collect()
}

/// A v2 data directory without orphan rows. Upgrading it never changes
/// the v2 database, so its files can be compared byte for byte.
pub(crate) fn clean_v2(root: &Path) {
    droppedneedle_tool::test_support::fixture::build_v2_fixture(root).expect("fixture builds");
    droppedneedle_tool::test_support::fixture::delete_orphan_rows(
        &root.join("cache").join("library.db"),
    )
    .expect("repair runs");
}

/// Add one v2 user per name, each in its own transaction, and leave every
/// one only in the `-wal` file beside `db`, as v2 2.15 does even when it
/// stops cleanly: it never checkpoints on close, so the `-shm` stays too.
pub(crate) fn users_in_wal(db: &Path, names: &[&str]) {
    let conn = rusqlite::Connection::open(db).expect("v2 database opens");
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .expect("journal mode set");
    assert_eq!(mode, "wal");
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .expect("no checkpoint on close");
    let before = std::fs::read(db).expect("database reads");
    for name in names {
        conn.execute(
            "INSERT INTO auth_users (id, display_name, role, created_at)
             VALUES (?1, ?2, 'user', '2026-11-01T00:00:00+00:00')",
            rusqlite::params![uuid::Uuid::new_v4().to_string(), name],
        )
        .expect("user added");
    }
    drop(conn);
    assert_eq!(
        std::fs::read(db).expect("database reads"),
        before,
        "the users are only in the -wal file"
    );
}

/// What a v2 killed while writing leaves: the `-wal` file's last frame is
/// cut in half, so its transaction never committed, and no `-shm`.
pub(crate) fn kill_mid_write(db: &Path) {
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    let bytes = std::fs::read(&wal).expect("wal reads");
    let header = bytes.get(8..12).expect("wal header");
    let page_size = u64::from(u32::from_be_bytes(header.try_into().expect("four bytes")));
    let frame = 24 + page_size;
    let length = u64::try_from(bytes.len()).expect("length fits");
    assert_eq!((length - 32) % frame, 0, "the wal holds whole frames");
    assert!(length >= 32 + 2 * frame, "more than one frame");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&wal)
        .and_then(|file| file.set_len(length - frame / 2))
        .expect("wal torn");
    let shm = PathBuf::from(format!("{}-shm", db.display()));
    std::fs::remove_file(&shm).expect("shm removed");
}

/// The display names in the `auth_users` table of the database at `db`.
pub(crate) fn user_names(db: &Path) -> Vec<String> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("database opens");
    let mut statement = conn
        .prepare("SELECT display_name FROM auth_users ORDER BY display_name")
        .expect("names query");
    statement
        .query_map([], |row| row.get(0))
        .expect("names read")
        .collect::<Result<_, _>>()
        .expect("names read")
}

/// The trees without v2's `-shm` index: telling v2 from v3 reads a
/// database through its `-wal` file, and SQLite keeps its reader marks in
/// that index, as the server's own start does.
pub(crate) fn without_shm((config, cache): (Tree, Tree)) -> (Tree, Tree) {
    let keep = |tree: Tree| {
        tree.into_iter()
            .filter(|(path, _)| path.file_name().is_none_or(|name| name != "library.db-shm"))
            .collect()
    };
    (keep(config), keep(cache))
}

/// Folders (`None`) and files (their bytes) by relative path.
pub(crate) type Tree = BTreeMap<PathBuf, Option<Vec<u8>>>;

/// Everything under `dir`. The data lock files are left out: taking a
/// lock creates its file and nothing ever removes it.
fn tree(dir: &Path) -> Tree {
    fn walk(top: &Path, dir: &Path, found: &mut Tree) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("entry reads").path();
            if path
                .file_name()
                .is_some_and(|name| name == "library.db.lock" || name == "library.db.server.lock")
            {
                continue;
            }
            let relative = path.strip_prefix(top).expect("under top").to_owned();
            if path.is_dir() {
                found.insert(relative, None);
                walk(top, &path, found);
            } else {
                found.insert(relative, Some(std::fs::read(&path).expect("file reads")));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(dir, dir, &mut found);
    found
}

/// The config and cache folders of the data directory under `root`.
pub(crate) fn data_trees(root: &Path) -> (Tree, Tree) {
    (tree(&root.join("config")), tree(&root.join("cache")))
}

/// The same two folders as the upgrade keeps them, in its backup.
pub(crate) fn backup_trees(root: &Path) -> (Tree, Tree) {
    (
        tree(&root.join("config").join("v2-backup")),
        tree(&root.join("cache").join("v2-backup")),
    )
}

fn schema_stamp(db: &Path) -> i64 {
    rusqlite::Connection::open(db)
        .expect("database opens")
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("stamp reads")
}

/// True when the data directory under `root` holds a migrated v3 database
/// and none of the upgrade's temporary files.
fn is_v3(root: &Path) -> bool {
    let cache = root.join("cache");
    schema_stamp(&cache.join("library.db")) > 0
        && root.join("config").join("data_enc.key").is_file()
        && !cache.join(".upgrade-work").exists()
        && !cache.join(".upgrade-check").exists()
        && !cache.join(".upgrade-in-progress").exists()
}

fn upgrade_dirs(root: &Path) -> data_dirs::DataDirs {
    data_dirs::DataDirs::from_config(&droppedneedle_kernel::config::AppConfig::with_root(0, root))
}

/// The upgrade through the library, for the failure points the tool has
/// no switch for.
pub(crate) async fn upgrade_with_fault(
    root: &Path,
    fault: upgrade::Fault,
) -> Result<upgrade::Upgraded, upgrade::UpgradeError> {
    let request = upgrade::UpgradeRequest {
        dirs: upgrade_dirs(root),
        keep_backup: true,
        v2_commit: None,
        base_path: String::new(),
        callbacks_changed: false,
        fault: Some(fault),
    };
    upgrade::run(&request, &mut |_| {}).await
}

/// One command turns a v2 data directory into a v3 one where it stands:
/// the v2 files end up in the two backup folders, the import matches an
/// export and import done by hand, and nothing temporary is left. The
/// check before it changes nothing and counts what then moves, and with
/// `--progress json` stdout holds only lines the server can read: the
/// steps in order, progress within each step's total, and one result
/// matching the saved report.
#[test]
fn upgrade_turns_a_v2_directory_into_v3_in_place() {
    let scratch = scratch_dir("upgrade");
    let root = scratch.join("data");
    let fixture =
        droppedneedle_tool::test_support::fixture::build_v2_fixture(&root).expect("fixture builds");
    let config_path = root.join("config").join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).expect("config reads"))
            .expect("config parses");
    config["contact_email"] = "ops@example.org".into();
    std::fs::write(&config_path, config.to_string()).expect("config writes");

    let unchecked = data_trees(&root);
    let checked = tool_in(&root, &["upgrade", "--check", "--progress", "json"]);
    assert!(checked.status.success(), "stderr: {}", stderr_of(&checked));
    let lines = json_lines(&checked);
    let [
        Line {
            event: Event::Check(check),
            ..
        },
    ] = lines.as_slice()
    else {
        panic!("one check line: {lines:?}");
    };
    assert_eq!(check.layout, FoundLayout::V2);
    assert_eq!(check.blockers, []);
    assert_eq!(check.warnings, []);
    assert_eq!(
        check.orphans, 2,
        "the follow and approval of a deleted user"
    );
    let counts = check.counts.clone().expect("the check exported");
    assert_eq!(data_trees(&root), unchecked);
    assert!(!root.join("cache").join("library.db.lock").exists());

    let run = tool_in(&root, &["upgrade", "--progress", "json"]);
    assert!(run.status.success(), "stderr: {}", stderr_of(&run));
    assert!(is_v3(&root));
    let settings = settings_in(&root.join("cache").join("library.db"));
    assert_eq!(settings["instance_id"], fixture.instance_id.as_str());
    assert!(
        settings.contains_key("key_check"),
        "the new key's check is stored"
    );
    assert!(
        !root.join("config").join("config.json").exists(),
        "v3 keeps its settings in the database"
    );

    // The v2 files are kept, each in its own folder's backup.
    let config_backup = root.join("config").join("v2-backup");
    let cache_backup = root.join("cache").join("v2-backup");
    assert!(config_backup.join(".env").is_file());
    assert!(config_backup.join("config.json").is_file());
    assert_eq!(schema_stamp(&cache_backup.join("library.db")), 0);

    // The fixture's follow and approval of a deleted user are dropped on a
    // scratch copy during upgrade (leaving the v2 backup untouched), and the
    // summary says so, on stderr beside the lines.
    let text = stderr_of(&run);
    assert!(
        text.contains("Removed 2 follows and approvals that belonged to deleted users"),
        "stderr: {text}"
    );
    // The contact address cannot move to settings, so the summary says what
    // to do, and names the key among what stayed behind.
    assert!(
        text.contains("Set CONTACT_EMAIL=ops@example.org in your environment"),
        "stderr: {text}"
    );
    assert!(
        text.contains("\n  contact_email (v3 reads"),
        "stderr: {text}"
    );
    let backup_orphans: i64 = rusqlite::Connection::open(cache_backup.join("library.db"))
        .expect("v2 backup database opens")
        .query_row(
            "SELECT (SELECT count(*) FROM user_followed_artists
                     WHERE user_id NOT IN (SELECT id FROM auth_users))
                  + (SELECT count(*) FROM auto_download_approvals
                     WHERE user_id NOT IN (SELECT id FROM auth_users))",
            [],
            |row| row.get(0),
        )
        .expect("v2 backup orphans count");
    assert_eq!(
        backup_orphans, 2,
        "v2-backup/library.db must remain untouched during orphan repair"
    );
    let v3_orphans: i64 = rusqlite::Connection::open(root.join("cache").join("library.db"))
        .expect("v3 database opens")
        .query_row(
            "SELECT (SELECT count(*) FROM acquire_followed_artists
                     WHERE user_id NOT IN (SELECT id FROM auth_users))
                  + (SELECT count(*) FROM auto_download_approvals
                     WHERE user_id NOT IN (SELECT id FROM auth_users))",
            [],
            |row| row.get(0),
        )
        .expect("v3 orphans count");
    assert_eq!(v3_orphans, 0);

    // The same counts as the export and import commands give by hand.
    let manual_root = scratch.join("manual");
    let (manual_fixture, export) = repaired_export(&manual_root);
    let pass = passphrase_file(&manual_root, "operator-passphrase");
    let manual = Command::new(tool())
        .args(["import", "--file"])
        .arg(&export)
        .args(["--db"])
        .arg(manual_root.join("v3").join("cache").join("library.db"))
        .args(["--config-dir"])
        .arg(manual_root.join("v3").join("config"))
        .args(["--passphrase-file"])
        .arg(&pass)
        .args(["--v2-config"])
        .arg(manual_fixture.root.join("config").join("config.json"))
        .output()
        .expect("tool runs");
    assert!(manual.status.success(), "stderr: {}", stderr_of(&manual));
    let manual: serde_json::Value =
        serde_json::from_slice(&manual.stdout).expect("import prints one JSON object");
    let report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("cache").join("upgrade-report.json")).expect("report saved"),
    )
    .expect("report parses");
    assert_eq!(report["entities"], manual["entities"]);
    assert_eq!(report["entities"]["user"]["imported"], 2);

    let lines = json_lines(&run);
    let (last, before_last) = lines.split_last().expect("the run wrote lines");
    let mut steps = Vec::new();
    let mut current = None;
    for line in before_last {
        match &line.event {
            Event::Step(step) => {
                steps.push(step.step);
                current = Some((step.step, step.total));
            }
            Event::Progress(progress) => {
                let (step, total) = current.expect("a step started first");
                assert_eq!(progress.step, step);
                assert!(progress.done <= total.expect("a step with progress has a total"));
            }
            other => panic!("only the last line ends the run: {other:?}"),
        }
    }
    assert_eq!(
        steps,
        [
            StepId::MoveAside,
            StepId::Export,
            StepId::ExportAgain,
            StepId::DryRun,
            StepId::Import,
        ]
    );
    assert!(before_last.iter().any(|line| matches!(
        &line.event,
        Event::Progress(progress)
            if progress.step == StepId::MoveAside && progress.done == upgrade::DATA_FOLDERS
    )));
    let Event::Result(finished) = &last.event else {
        panic!("the run ends with a result: {last:?}");
    };
    assert_eq!(finished.outcome, Outcome::Upgraded);
    let summary = finished.summary.as_ref().expect("an upgrade has a summary");
    let imported: BTreeMap<String, u64> = report["entities"]
        .as_object()
        .expect("entities are an object")
        .iter()
        .filter_map(|(name, counts)| Some((name.clone(), counts["imported"].as_u64()?)))
        .filter(|(_, imported)| *imported > 0)
        .collect();
    assert_eq!(summary.moved, imported);
    assert_eq!(
        summary.report,
        root.join("cache")
            .join("upgrade-report.json")
            .display()
            .to_string()
    );
    // The check counts what the export carries, which the import moves
    // unless its report lists a record it left out.
    assert_eq!(counts.get("user"), Some(&2));
    for (name, imported) in &imported {
        let carried = counts.get(name).copied().unwrap_or_default();
        assert!(
            carried >= *imported,
            "{name}: {carried} carried, {imported} moved"
        );
    }

    // A second run finds v3 and changes nothing.
    let before = data_trees(&root);
    let again = tool_in(&root, &["upgrade"]);
    assert!(again.status.success(), "stderr: {}", stderr_of(&again));
    assert!(String::from_utf8_lossy(&again.stdout).contains("Nothing to do"));
    assert_eq!(data_trees(&root), before);

    // The backup goes once the user asks, and only the backup.
    let removed = tool_in(&root, &["remove-v2-backup"]);
    assert!(removed.status.success(), "stderr: {}", stderr_of(&removed));
    assert!(!config_backup.exists() && !cache_backup.exists());
    assert!(is_v3(&root));
}

/// A v2 that signs in through single sign-on, imports Spotify playlists
/// and has a MusicBrainz contribution open: the upgrade lists the
/// addresses to change and stops with exit code 3 before it locks or moves
/// anything, and the export stops the same way. With --callbacks-changed it
/// upgrades, and the report names what the operator acknowledged.
#[test]
fn upgrade_stops_until_callback_addresses_are_changed() {
    let scratch = scratch_dir("callbacks");
    let root = scratch.join("data");
    droppedneedle_tool::test_support::fixture::build_v2_fixture_with_callbacks(&root)
        .expect("fixture builds");
    let oidc_v3 = "https://music.example.com/api/v3/auth/oidc/callback";
    let spotify_v3 = "https://music.example.com/api/v3/acquire/spotify/auth/callback";
    let before = data_trees(&root);

    let stopped = tool_in(&root, &["upgrade"]);
    let message = stderr_of(&stopped);
    assert_eq!(stopped.status.code(), Some(3), "stderr: {message}");
    for line in [
        format!(
            "  from  {}",
            droppedneedle_tool::test_support::fixture::CALLBACKS_OIDC_REDIRECT
        ),
        format!("  to    {oidc_v3}"),
        format!("  to    {spotify_v3}"),
        "MusicBrainz contributions: 1 edit open".to_owned(),
        "run the upgrade again with --callbacks-changed".to_owned(),
    ] {
        assert!(message.contains(&line), "{line:?} in stderr: {message}");
    }
    assert_eq!(data_trees(&root), before);
    assert!(!root.join("cache").join("library.db.lock").exists());

    let export = scratch.join("export.json");
    let root_arg = root.to_str().expect("utf-8 path");
    let out_arg = export.to_str().expect("utf-8 path");
    let refused = tool_in(&root, &["export", "--v2-root", root_arg, "--out", out_arg]);
    assert_eq!(
        refused.status.code(),
        Some(3),
        "stderr: {}",
        stderr_of(&refused)
    );
    assert!(!export.exists());

    let upgraded = tool_in(&root, &["upgrade", "--callbacks-changed"]);
    assert!(
        upgraded.status.success(),
        "stderr: {}",
        stderr_of(&upgraded)
    );
    assert!(is_v3(&root));
    let report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("cache").join("upgrade-report.json")).expect("report saved"),
    )
    .expect("report parses");
    assert_eq!(
        report["acknowledged"],
        serde_json::json!([
            {"feature": "single_sign_on", "new_address": oidc_v3},
            {"feature": "spotify", "new_address": spotify_v3},
            {"feature": "musicbrainz_contributions"},
        ])
    );
}

/// Every text value in every table of the database at `db` that is, or
/// holds in JSON, `v3:` ciphertext.
fn sealed_values(db: &Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(db).expect("database opens");
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .expect("tables list")
        .query_map([], |row| row.get(0))
        .expect("tables read")
        .collect::<Result<_, _>>()
        .expect("table names read");
    let mut found = Vec::new();
    for table in tables {
        let columns: Vec<String> = connection
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .expect("columns list")
            .query_map([], |row| row.get(0))
            .expect("columns read")
            .collect::<Result<_, _>>()
            .expect("column names read");
        for column in columns {
            let hits: i64 = connection
                .query_row(
                    &format!(
                        "SELECT count(*) FROM \"{table}\" WHERE CAST(\"{column}\" AS TEXT) \
                         GLOB 'v3:*' OR CAST(\"{column}\" AS TEXT) GLOB '*\"v3:*'"
                    ),
                    [],
                    |row| row.get(0),
                )
                .expect("column scans");
            if hits > 0 {
                found.push(format!("{table}.{column}"));
            }
        }
    }
    found
}

/// A key that is lost for good: `reset-key` refuses while the key file
/// belongs to the database, and an import refuses a key that does not.
/// With the key lost, it clears every sealed value, keeps the replaced
/// key, prints no secret, and the server starts on the result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reset_key_clears_every_secret_of_a_lost_key() {
    let scratch = scratch_dir("reset-key");
    let root = scratch.join("data");
    droppedneedle_tool::test_support::fixture::build_v2_fixture(&root).expect("fixture builds");
    let upgraded = tool_in(&root, &["upgrade"]);
    assert!(
        upgraded.status.success(),
        "stderr: {}",
        stderr_of(&upgraded)
    );
    let db = root.join("cache").join("library.db");
    let config = root.join("config");
    let key = config.join("data_enc.key");
    assert!(!sealed_values(&db).is_empty());

    let before = (tree(&config), settings_in(&db), sealed_values(&db));
    let refused = tool_in(&root, &["reset-key", "--yes"]);
    assert_eq!(refused.status.code(), Some(1), "{}", stderr_of(&refused));
    assert!(stderr_of(&refused).contains("belongs to this database"));
    assert_eq!(
        (tree(&config), settings_in(&db), sealed_values(&db)),
        before
    );

    std::fs::remove_file(&key).expect("key removes");
    droppedneedle_kernel::runtime_config::Crypto::mint_file(&key).expect("another key");
    let wrong = std::fs::read(&key).expect("key reads");
    // The export comes from the v2 files the upgrade kept in its backup.
    let export = scratch.join("export.json");
    droppedneedle_tool::export::export_v2_to_file(
        &droppedneedle_tool::export::ExportRequest {
            v2: droppedneedle_tool::export::v2dir::V2Dirs {
                config_dir: config.join("v2-backup"),
                cache_dir: root.join("cache").join("v2-backup"),
                plugins_dir: root.join("plugins"),
            },
            db_path: None,
            passphrase: droppedneedle_kernel::runtime_config::Secret::new("operator-passphrase"),
            exported_at: None,
            v2_commit: None,
        },
        &export,
    )
    .expect("export of the kept v2 files writes");
    let pass = passphrase_file(&scratch, "operator-passphrase");
    let import = Command::new(tool())
        .args(["import", "--file"])
        .arg(&export)
        .args(["--db"])
        .arg(&db)
        .args(["--config-dir"])
        .arg(&config)
        .args(["--passphrase-file"])
        .arg(&pass)
        .output()
        .expect("tool runs");
    assert_eq!(import.status.code(), Some(1), "{}", stderr_of(&import));
    assert!(
        stderr_of(&import).contains("does not belong"),
        "{}",
        stderr_of(&import)
    );
    assert_eq!(settings_in(&db), before.1);

    let reset = tool_in(&root, &["reset-key", "--yes"]);
    assert!(reset.status.success(), "stderr: {}", stderr_of(&reset));
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&reset.stdout),
        stderr_of(&reset)
    );
    assert!(!output.contains("plaintext"), "{output}");
    assert!(output.contains("app passwords revoked"), "{output}");
    assert_eq!(sealed_values(&db), Vec::<String>::new());
    assert_eq!(
        std::fs::read(config.join("data_enc.key.old")).expect("old key kept"),
        wrong
    );
    assert_ne!(std::fs::read(&key).expect("new key"), wrong);
    assert!(!config.join("data_enc.key.new").exists());

    let built = droppedneedle::bootstrap::build_with(
        droppedneedle_kernel::config::AppConfig::with_root(0, &root),
        common::closed_outbound(),
    )
    .await
    .expect("the server starts after the reset");
    drop(built.state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener binds");
    let stopped =
        droppedneedle::bootstrap::serve(listener, built.router, built.background, async {}).await;
    assert!(stopped.outcome.is_ok(), "{:?}", stopped.outcome);
}

/// A locked-out admin who only ever used single sign-on gets a recovery
/// code from the host, with the server stopped. The web reset takes the
/// code once and gives the account its first password; the admin route
/// still refuses such an account.
#[tokio::test]
async fn recovery_code_from_the_host_gives_a_locked_out_admin_a_password() {
    use crate::common::auth::AuthRig;
    use droppedneedle_auth::prod::{AuthDb, Passwords, Sessions, Users};
    use droppedneedle_auth::session::login::{
        LoginContext, LoginRequest, LoginService, TransportParam,
    };
    use droppedneedle_auth::session::store::{SessionKind, SessionRecord};
    use droppedneedle_auth::session::tokens;
    use droppedneedle_auth::users::models::PasswordReset;
    use droppedneedle_auth::users::services;

    const NEW_PASSWORD: &str = "a brand new password 99";
    let scratch = scratch_dir("recovery-code");
    let root = scratch.join("data");
    droppedneedle_tool::test_support::fixture::build_v2_fixture(&root).expect("fixture builds");
    let upgraded = tool_in(&root, &["upgrade"]);
    assert!(
        upgraded.status.success(),
        "stderr: {}",
        stderr_of(&upgraded)
    );
    let db_path = root.join("cache").join("library.db");
    let count = |sql: &str| -> i64 {
        rusqlite::Connection::open(&db_path)
            .expect("database opens")
            .query_row(sql, [], |row| row.get(0))
            .expect("count reads")
    };
    const CODES: &str = "SELECT count(*) FROM auth_password_recovery_codes";
    const ALICE_CODES: &str = "SELECT count(*) FROM auth_password_recovery_codes WHERE user_id = \
        (SELECT id FROM auth_users WHERE username = 'alice')";
    const ALICE_SIGN_INS: &str = "SELECT group_concat(provider, ',') FROM (SELECT provider \
        FROM auth_providers WHERE user_id = (SELECT id FROM auth_users WHERE username = 'alice') \
        ORDER BY provider)";
    let alice_sign_ins = || -> String {
        rusqlite::Connection::open(&db_path)
            .expect("database opens")
            .query_row(ALICE_SIGN_INS, [], |row| row.get(0))
            .expect("providers read")
    };
    // Alice, the admin, signs in through single sign-on only.
    rusqlite::Connection::open(&db_path)
        .expect("database opens")
        .execute_batch(
            "DELETE FROM auth_providers WHERE provider = 'local' AND provider_uid = 'alice';
             INSERT INTO auth_providers (id, user_id, provider, provider_uid, created_at)
             SELECT 'prov-alice-oidc', id, 'oidc', 'sub-alice', 1704067200000
             FROM auth_users WHERE username = 'alice';",
        )
        .expect("alice is single sign-on only");
    assert_eq!(alice_sign_ins(), "oidc");
    let before = count(CODES);

    let refused = |args: &[&str], says: &str| {
        let run = tool_in(&root, args);
        assert_eq!(run.status.code(), Some(1), "stderr: {}", stderr_of(&run));
        assert!(run.stdout.is_empty(), "a refusal prints no code");
        assert!(
            stderr_of(&run).contains(says),
            "stderr: {}",
            stderr_of(&run)
        );
    };
    {
        let _server = shared_lock(&db_path);
        refused(&["recovery-code", "alice"], "Stop the server");
        refused(&["recovery-code", "--list-admins"], "Stop the server");
    }
    // A dash-led argument is a flag, never a username, and help answers
    // even while the server holds the data directory.
    refused(&["recovery-code", "-x"], "unknown flag");
    {
        let _server = shared_lock(&db_path);
        let help = tool_in(&root, &["recovery-code", "-h"]);
        assert!(help.status.success(), "stderr: {}", stderr_of(&help));
        assert!(String::from_utf8_lossy(&help.stdout).contains("--list-admins"));
    }
    refused(&["recovery-code", "nobody"], "No user named");
    refused(&["recovery-code", "--", "--nobody"], "No user named");
    assert_eq!(count(CODES), before, "a refusal writes nothing");

    // Only the admin is listed: bob is trusted.
    let listed = tool_in(&root, &["recovery-code", "--list-admins"]);
    assert!(listed.status.success(), "stderr: {}", stderr_of(&listed));
    assert_eq!(String::from_utf8_lossy(&listed.stdout), "alice\n");

    // An account with a password gets a plain code.
    let bob = tool_in(&root, &["recovery-code", "bob"]);
    assert!(bob.status.success(), "stderr: {}", stderr_of(&bob));
    assert!(!stderr_of(&bob).contains("no password yet"));

    let run = tool_in(&root, &["recovery-code", "Alice"]);
    assert!(run.status.success(), "stderr: {}", stderr_of(&run));
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let code = stdout.trim_end_matches('\n');
    let groups: Vec<&str> = code.split('-').collect();
    assert!(
        groups.len() == 5
            && groups
                .iter()
                .all(|group| group.len() == 4 && group.bytes().all(|b| b.is_ascii_alphanumeric())),
        "stdout is the code and nothing else: {stdout:?}"
    );
    let stderr = stderr_of(&run);
    assert!(!stderr.contains(code), "the code prints once");
    assert!(stderr.contains("no password yet"), "stderr: {stderr}");
    let stored: i64 = count(&format!(
        "SELECT count(*) FROM auth_password_recovery_codes WHERE code_hash LIKE '%{}%'",
        code.replace('-', "")
    ));
    assert_eq!(stored, 0, "only a hash is kept");
    assert_eq!(count(ALICE_CODES), 1);

    // The services the web routes call, over the same database.
    let runtime = droppedneedle_kernel::db::open_runtime(&droppedneedle_kernel::db::DbConfig::new(
        &db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .expect("database opens");
    let auth_db = AuthDb::new(
        runtime.db(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    // The rig's settings live apart from the imported ones, which are
    // sealed with the server's own key.
    let rig_settings = crate::common::ScratchDir::new("cli-rig-settings");
    let platform = crate::common::TestPlatform::on(runtime.db(), &rig_settings)
        .settings(crate::common::config_store(&rig_settings))
        .build()
        .await;
    let rig = AuthRig::on(&platform);
    let deps = rig.deps.clone();
    let alice = deps
        .users
        .get_by_username("alice")
        .await
        .expect("store reads")
        .expect("alice exists");

    // An admin in the web UI cannot do what the host command just did, and
    // a refused attempt leaves the host's code alone.
    assert!(
        services::admin_mint_recovery_code(
            &deps,
            &common::auth::test_admin("host-admin"),
            &alice.id
        )
        .await
        .is_err(),
        "the admin route refuses an account with no password"
    );

    let sessions = Sessions::new(
        &auth_db,
        std::sync::Arc::new(droppedneedle_kernel::ids::UuidGenerator),
    );
    let login = LoginService::new(sessions.clone(), Passwords::new(), Users::new(&auth_db));
    let sign_in = || {
        login.login(
            LoginRequest {
                username: "alice".to_owned(),
                password: NEW_PASSWORD.to_owned(),
                transport: TransportParam::Bearer,
            },
            LoginContext {
                user_agent: None,
                now_unix: droppedneedle_kernel::clock::Clock::now_unix(
                    &droppedneedle_kernel::clock::SystemClock,
                ),
            },
        )
    };
    assert!(sign_in().await.is_err(), "no password before the reset");
    let now =
        droppedneedle_kernel::clock::Clock::now_unix(&droppedneedle_kernel::clock::SystemClock);
    sessions
        .seed(SessionRecord {
            id: "sess-alice".to_owned(),
            user_id: alice.id.clone(),
            token_hash: tokens::hash_token("a session from before the reset"),
            kind: SessionKind::Standard,
            label: None,
            issued_at: now,
            expires_at: tokens::expires_at(now),
            last_seen_at: now,
            revoked: false,
            user_agent: None,
        })
        .await
        .expect("session inserts");
    let reset = PasswordReset {
        username: "alice".to_owned(),
        recovery_code: code.to_owned(),
        new_password: NEW_PASSWORD.to_owned(),
    };
    services::reset_password(&deps, &reset)
        .await
        .expect("the code sets the first password");
    assert!(
        services::reset_password(&deps, &reset).await.is_err(),
        "a used code is refused"
    );
    // Read before the sign-in below, which sweeps revoked sessions.
    let revoked: i64 = runtime.db().one(
        "SELECT revoked FROM auth_tokens WHERE id = 'sess-alice'",
        [],
    );
    assert_eq!(revoked, 1, "the reset ends the sessions from before it");
    assert_eq!(sign_in().await.expect("sign-in works").user_id, alice.id);
    runtime.shutdown().await;
    assert_eq!(count(ALICE_CODES), 0, "the code is gone once used");
}

/// A run that cannot finish leaves the v2 data directory as it found it,
/// byte for byte, whether it stops before or after the files moved.
#[tokio::test]
async fn a_failed_upgrade_leaves_the_v2_directory_as_it_was() {
    let scratch = scratch_dir("upgrade-fails");
    let root = scratch.join("data");
    clean_v2(&root);
    let key_file = root.join("config").join(".env");
    let key = std::fs::read(&key_file).expect("key reads");
    let original = data_trees(&root);

    // A running server holds the data lock: refused.
    {
        let _server = shared_lock(&root.join("cache").join("library.db"));
        let run = tool_in(&root, &["upgrade"]);
        assert!(!run.status.success());
        assert!(
            stderr_of(&run).contains("Stop the server"),
            "stderr: {}",
            stderr_of(&run)
        );
        assert_eq!(data_trees(&root), original);
    }

    // No key file: refused before anything moves.
    std::fs::remove_file(&key_file).expect("key removed");
    let keyless = data_trees(&root);
    let run = tool_in(&root, &["upgrade"]);
    assert!(!run.status.success());
    assert!(
        stderr_of(&run).contains("V2_KEY_NOT_FOUND"),
        "stderr: {}",
        stderr_of(&run)
    );
    assert_eq!(data_trees(&root), keyless);

    // A key that does not open the stored secrets: the export fails after
    // the files moved aside, and they are moved back.
    let other_key =
        droppedneedle_tool::export::fernet::FernetKey::generate().expect("key generates");
    std::fs::write(
        &key_file,
        format!("DATA_ENC_KEY={}\n", other_key.to_base64()),
    )
    .expect("key writes");
    let mismatched = data_trees(&root);
    let run = tool_in(&root, &["upgrade"]);
    assert!(!run.status.success());
    assert!(
        stderr_of(&run).contains("V2_KEY_MISMATCH"),
        "stderr: {}",
        stderr_of(&run)
    );
    assert_eq!(data_trees(&root), mismatched);

    // The import fails just before it commits: the v3 files it had created
    // are deleted and the v2 files are moved back.
    std::fs::write(&key_file, key).expect("key restored");
    let failed = upgrade_with_fault(&root, upgrade::Fault::ImportFails).await;
    assert!(
        matches!(
            failed,
            Err(upgrade::UpgradeError::ImportFailed { dry_run: false, .. })
        ),
        "outcome: {failed:?}"
    );
    assert_eq!(data_trees(&root), original);
}

/// A killed run leaves a marker. The server refuses to start on it, and
/// the next run puts the v2 files back before it does anything else.
#[tokio::test]
async fn an_interrupted_upgrade_is_rolled_back_first() {
    let scratch = scratch_dir("upgrade-interrupted");
    let root = scratch.join("data");
    clean_v2(&root);
    // A server that refused to start on this folder left its lock file.
    let server_lock = root.join("cache").join("library.db.server.lock");
    std::fs::write(&server_lock, b"").expect("server lock writes");
    let original = data_trees(&root);
    let dirs = upgrade_dirs(&root);

    // Killed while the files were moving aside: some are in the backup,
    // the rest still in place. Going back deletes none of them.
    let killed = upgrade_with_fault(&root, upgrade::Fault::DiesWhileMoving).await;
    assert!(
        matches!(killed, Err(upgrade::UpgradeError::InjectedCrash)),
        "outcome: {killed:?}"
    );
    assert_eq!(
        data_dirs::check_bootable(&dirs),
        Err(data_dirs::BootRefusal::Interrupted)
    );
    // A run refused by a running server moves nothing itself, and still
    // says the v2 files are in the backup.
    {
        let _server = shared_lock(&root.join("cache").join("library.db"));
        let refused = tool_in(&root, &["upgrade", "--progress", "json"]);
        assert_eq!(refused.status.code(), Some(1));
        let lines = json_lines(&refused);
        let [
            Line {
                event: Event::Failed(failed),
                ..
            },
        ] = lines.as_slice()
        else {
            panic!("one failed line: {lines:?}");
        };
        assert_eq!(failed.code, Code::Locked);
        assert_eq!(failed.v2_files, V2Files::InBackup);
    }
    let undone = tool_in(&root, &["upgrade", "--undo", "--yes"]);
    assert!(undone.status.success(), "stderr: {}", stderr_of(&undone));
    assert_eq!(data_trees(&root), original);

    // The import fails and the run is killed while it puts the files back:
    // the v3 files are gone, some v2 files are in place again and the rest
    // still in the backup. The next run finishes the job and deletes none.
    let killed = upgrade_with_fault(&root, upgrade::Fault::DiesWhileRollingBack).await;
    assert!(
        matches!(killed, Err(upgrade::UpgradeError::InjectedCrash)),
        "outcome: {killed:?}"
    );
    assert!(root.join("config").join(".env").is_file());
    assert!(!root.join("cache").join("library.db").exists());
    assert_eq!(
        data_dirs::check_bootable(&dirs),
        Err(data_dirs::BootRefusal::Interrupted)
    );
    // The next server boot writes its lock file again before the rollback
    // goes on.
    std::fs::write(&server_lock, b"").expect("server lock writes");
    let undone = tool_in(&root, &["upgrade", "--undo", "--yes"]);
    assert!(undone.status.success(), "stderr: {}", stderr_of(&undone));
    assert_eq!(data_trees(&root), original);

    // Killed right after the import: the next run deletes the v3 files,
    // puts v2 back, and upgrades again from the start.
    let killed = upgrade_with_fault(&root, upgrade::Fault::DiesAfterImport).await;
    assert!(
        matches!(killed, Err(upgrade::UpgradeError::InjectedCrash)),
        "outcome: {killed:?}"
    );
    assert_eq!(
        data_dirs::check_bootable(&dirs),
        Err(data_dirs::BootRefusal::Interrupted)
    );
    let run = tool_in(&root, &["upgrade"]);
    assert!(run.status.success(), "stderr: {}", stderr_of(&run));
    assert!(
        stderr_of(&run).contains("An earlier upgrade did not finish"),
        "stderr: {}",
        stderr_of(&run)
    );
    assert!(is_v3(&root));
    assert_eq!(data_dirs::check_bootable(&dirs), Ok(()));
    assert_eq!(backup_trees(&root), original);
}

/// A check clears away the scratch folders that killed checks left in its
/// folder in the cache folder, half-made ones included, and leaves alone
/// the one a live check or run still holds, and the folder with it.
#[test]
fn a_check_keeps_a_live_copy_and_removes_a_dead_one() {
    let scratch = scratch_dir("upgrade-sweep");
    let root = scratch.join("data");
    droppedneedle_tool::test_support::fixture::build_v2_fixture(&root).expect("fixture builds");
    let check_dir = root.join("cache").join(".upgrade-check");
    std::fs::create_dir(&check_dir).expect("check folder");
    let live = ScratchFolder::create(&check_dir, CHECK_SCRATCH_PREFIX).expect("live folder");
    std::fs::write(live.path().join("library.db"), b"live").expect("live copy");
    let unlocked = check_dir.join(format!("{CHECK_SCRATCH_PREFIX}unlocked"));
    let half_made = check_dir.join(format!("{UNLOCKED_PREFIX}killed"));
    for dead in [&unlocked, &half_made] {
        std::fs::create_dir(dead).expect("dead folder");
        std::fs::write(dead.join("library.db"), b"dead").expect("dead copy");
    }
    let killed = ScratchFolder::create(&check_dir, CHECK_SCRATCH_PREFIX).expect("killed folder");
    std::fs::write(killed.path().join("library.db"), b"killed").expect("killed copy");
    let killed_path = killed.path().to_owned();
    drop(killed);

    let request = upgrade::UpgradeRequest {
        dirs: upgrade_dirs(&root),
        keep_backup: true,
        v2_commit: None,
        base_path: String::new(),
        callbacks_changed: false,
        fault: None,
    };
    let checked = upgrade::check(&request);
    assert_eq!(checked.blockers, []);
    assert!(
        live.path().join("library.db").is_file(),
        "the live copy stays"
    );
    assert!(!unlocked.exists(), "a folder without its lock is removed");
    assert!(!half_made.exists(), "a half-made folder is removed");
    assert!(!killed_path.exists(), "a killed check's folder is removed");
    live.remove().expect("live folder removed");
}

/// A database reached through a link is refused before anything moves, as
/// the server never opens its database through one: a cache folder that is
/// a link, and a v2 database file that is one, whose `-wal` file SQLite
/// keeps beside what it points at. The check lists it with what to do and
/// exports nothing, and the upgrade and a fresh start stop before the move.
/// A database on a network or FUSE filesystem meets the same refusals; no
/// test here can mount one.
#[test]
fn a_database_behind_a_link_is_refused_before_anything_moves() {
    let scratch = scratch_dir("upgrade-link");
    let folder_link = scratch.join("folder");
    clean_v2(&folder_link);
    let real = scratch.join("real-cache");
    std::fs::rename(folder_link.join("cache"), &real).expect("cache moves");
    std::os::unix::fs::symlink(&real, folder_link.join("cache")).expect("folder link");
    let file_link = scratch.join("file");
    clean_v2(&file_link);
    let db = file_link.join("cache").join("library.db");
    let elsewhere = scratch.join("elsewhere.db");
    assert!(!PathBuf::from(format!("{}-wal", db.display())).exists());
    std::fs::rename(&db, &elsewhere).expect("database moves");
    std::os::unix::fs::symlink(&elsewhere, &db).expect("file link");

    for (root, fix) in [
        (&folder_link, "not a link to it"),
        (&file_link, "in place of the link"),
    ] {
        let before = data_trees(root);
        let checked = tool_in(root, &["upgrade", "--check", "--progress", "json"]);
        assert_eq!(
            checked.status.code(),
            Some(1),
            "stderr: {}",
            stderr_of(&checked)
        );
        let lines = json_lines(&checked);
        let [
            Line {
                event: Event::Check(check),
                ..
            },
        ] = lines.as_slice()
        else {
            panic!("one check line: {lines:?}");
        };
        let [blocker] = check.blockers.as_slice() else {
            panic!("one blocker: {:?}", check.blockers);
        };
        assert_eq!(blocker.code, Code::DatabaseBehindLink);
        assert!(blocker.fix.contains(fix), "{blocker:?}");
        assert_eq!(check.counts, None, "nothing was exported");
        assert_eq!(data_trees(root), before);

        for args in [
            &["upgrade", "--progress", "json"][..],
            &["upgrade", "--fresh", "--yes", "--progress", "json"],
        ] {
            let run = tool_in(root, args);
            assert_eq!(run.status.code(), Some(1), "{args:?}: {}", stderr_of(&run));
            let lines = json_lines(&run);
            let [
                Line {
                    event: Event::Failed(failed),
                    ..
                },
            ] = lines.as_slice()
            else {
                panic!("{args:?}: only a failed line, no step: {lines:?}");
            };
            assert_eq!(failed.code, Code::DatabaseBehindLink, "{args:?}");
            assert_eq!(failed.v2_files, V2Files::Untouched, "{args:?}");
            assert_eq!(data_trees(root), before, "{args:?} moved nothing");
        }
    }
}

/// A v2 older than its last release lacks values v3 needs, here every
/// playlist's name. The check runs the import's own check of the export's
/// bundle, so it says so before anything moves, and names the release to
/// update to.
#[test]
fn the_check_refuses_a_v2_too_old_to_upgrade() {
    let scratch = scratch_dir("upgrade-old-v2");
    let root = scratch.join("data");
    clean_v2(&root);
    rusqlite::Connection::open(root.join("cache").join("library.db"))
        .expect("v2 database opens")
        .execute_batch("ALTER TABLE library_playlists DROP COLUMN name")
        .expect("playlist names dropped");
    let before = data_trees(&root);

    let checked = tool_in(&root, &["upgrade", "--check", "--progress", "json"]);
    assert_eq!(
        checked.status.code(),
        Some(1),
        "stderr: {}",
        stderr_of(&checked)
    );
    let lines = json_lines(&checked);
    let [
        Line {
            event: Event::Check(check),
            ..
        },
    ] = lines.as_slice()
    else {
        panic!("one check line: {lines:?}");
    };
    let [blocker] = check.blockers.as_slice() else {
        panic!("one blocker: {:?}", check.blockers);
    };
    assert_eq!(blocker.code, Code::V2TooOld);
    assert!(
        blocker
            .message
            .contains("BUNDLE_COLUMN_MISSING: playlist has no name values"),
        "{}",
        blocker.message
    );
    assert!(blocker.fix.contains("v2.15.0"), "{}", blocker.fix);
    assert_eq!(data_trees(&root), before);

    // Run without the check, the upgrade finds it only after the move, puts
    // the v2 files back and says the same.
    let run = tool_in(&root, &["upgrade", "--progress", "json"]);
    assert_eq!(run.status.code(), Some(1), "stderr: {}", stderr_of(&run));
    let Some(Line {
        event: Event::Failed(failed),
        ..
    }) = json_lines(&run).pop()
    else {
        panic!("the run ends failed: {}", stderr_of(&run));
    };
    assert_eq!(failed.code, Code::V2TooOld);
    assert_eq!(failed.v2_files, V2Files::PutBack);
    assert!(
        failed
            .message
            .contains("image tag droppedneedle/droppedneedle:v2.15.0"),
        "{}",
        failed.message
    );
    assert_eq!(data_trees(&root), before);
}

/// `--undo --yes` deletes the v3 data and puts the v2 files back as they
/// were, after an upgrade or a fresh start. `--no-backup` keeps no v2
/// files, so there is nothing to undo. The v2 here stopped cleanly and
/// left its newest writes in its `-wal` file, as v2 2.15 does: the check
/// and the upgrade read them from a copy and never change v2's files.
#[test]
fn undo_returns_the_v2_files_and_no_backup_keeps_none() {
    let scratch = scratch_dir("upgrade-undo");
    let root = scratch.join("data");
    clean_v2(&root);
    let db = root.join("cache").join("library.db");
    users_in_wal(&db, &["Carol"]);
    let original = without_shm(data_trees(&root));

    let checked = tool_in(&root, &["upgrade", "--check", "--progress", "json"]);
    assert!(checked.status.success(), "stderr: {}", stderr_of(&checked));
    let lines = json_lines(&checked);
    let [
        Line {
            event: Event::Check(check),
            ..
        },
    ] = lines.as_slice()
    else {
        panic!("one check line: {lines:?}");
    };
    assert_eq!(check.blockers, []);
    let counts = check.counts.as_ref().expect("the check exported");
    assert_eq!(counts.get("user"), Some(&3), "Carol is counted");
    assert_eq!(without_shm(data_trees(&root)), original);

    let run = tool_in(&root, &["upgrade"]);
    assert!(run.status.success(), "stderr: {}", stderr_of(&run));
    assert!(is_v3(&root));
    assert_eq!(user_names(&db), ["Alice", "Bob", "Carol"]);
    assert_eq!(without_shm(backup_trees(&root)), original);
    let upgraded = data_trees(&root);

    // Undo deletes the v3 data, so it asks for --yes first.
    let unconfirmed = tool_in(&root, &["upgrade", "--undo"]);
    assert!(!unconfirmed.status.success());
    assert!(
        stderr_of(&unconfirmed).contains("--yes"),
        "stderr: {}",
        stderr_of(&unconfirmed)
    );
    assert_eq!(data_trees(&root), upgraded);

    // A running server holds the data lock: refused.
    {
        let _server = shared_lock(&root.join("cache").join("library.db"));
        let refused = tool_in(&root, &["upgrade", "--undo", "--yes"]);
        assert!(!refused.status.success());
        assert!(
            stderr_of(&refused).contains("Stop the server"),
            "stderr: {}",
            stderr_of(&refused)
        );
        assert_eq!(data_trees(&root), upgraded);
    }

    // A link left in the cache folder is deleted with the v3 data. What it
    // points at, outside the two folders, is not.
    let outside = scratch.join("outside");
    std::fs::create_dir_all(&outside).expect("outside folder");
    std::fs::write(outside.join("keep.txt"), "mine").expect("outside file");
    let link = root.join("cache").join("link");
    std::os::unix::fs::symlink(&outside, &link).expect("link");

    let undone = tool_in(&root, &["upgrade", "--undo", "--yes"]);
    assert!(undone.status.success(), "stderr: {}", stderr_of(&undone));
    assert_eq!(without_shm(data_trees(&root)), original);
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert_eq!(
        std::fs::read(outside.join("keep.txt")).expect("target survives"),
        b"mine"
    );

    // Back on v2 there is nothing to undo, backup or not.
    let already_v2 = tool_in(&root, &["upgrade", "--undo", "--yes"]);
    assert!(!already_v2.status.success());
    assert!(
        stderr_of(&already_v2).contains("already holds v2 data"),
        "stderr: {}",
        stderr_of(&already_v2)
    );
    assert_eq!(without_shm(data_trees(&root)), original);

    // A fresh start never deletes the v2 files, so --no-backup is refused.
    // It keeps them byte for byte in the backup and leaves no v3 database,
    // so the server starts empty, and undo brings the folders back.
    let refused = tool_in(&root, &["upgrade", "--fresh", "--yes", "--no-backup"]);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stderr: {}",
        stderr_of(&refused)
    );
    assert_eq!(without_shm(data_trees(&root)), original);
    let fresh = tool_in(
        &root,
        &["upgrade", "--fresh", "--yes", "--progress", "json"],
    );
    assert!(fresh.status.success(), "stderr: {}", stderr_of(&fresh));
    assert!(matches!(
        json_lines(&fresh).last(),
        Some(Line {
            event: Event::Result(Finished {
                outcome: Outcome::StartedFresh,
                ..
            }),
            ..
        })
    ));
    assert_eq!(without_shm(backup_trees(&root)), original);
    assert!(!root.join("cache").join("library.db").exists());
    assert_eq!(data_dirs::check_bootable(&upgrade_dirs(&root)), Ok(()));
    let undone = tool_in(&root, &["upgrade", "--undo", "--yes", "--progress", "json"]);
    assert!(undone.status.success(), "stderr: {}", stderr_of(&undone));
    assert!(matches!(
        json_lines(&undone).last(),
        Some(Line {
            event: Event::Result(Finished {
                outcome: Outcome::Undone,
                ..
            }),
            ..
        })
    ));
    assert_eq!(without_shm(data_trees(&root)), original);

    let run = tool_in(&root, &["upgrade", "--no-backup"]);
    assert!(run.status.success(), "stderr: {}", stderr_of(&run));
    assert!(is_v3(&root));
    assert!(!root.join("config").join("v2-backup").exists());
    assert!(!root.join("cache").join("v2-backup").exists());

    let nothing_to_undo = tool_in(&root, &["upgrade", "--undo", "--yes"]);
    assert!(!nothing_to_undo.status.success());
    assert!(
        stderr_of(&nothing_to_undo).contains("no complete v2 backup"),
        "stderr: {}",
        stderr_of(&nothing_to_undo)
    );
    assert!(is_v3(&root));
}

/// A v2 that was killed: its newest committed users are only in its
/// `-wal` file, the last frame was cut short and there is no `-shm`. The
/// upgrade reads a recovered copy: SQLite keeps every committed write and
/// drops the torn transaction, as v2's own next start would, and v2's
/// files are never changed.
#[test]
fn a_killed_v2_upgrades_with_its_committed_writes() {
    let scratch = scratch_dir("upgrade-killed");
    let root = scratch.join("data");
    clean_v2(&root);
    let db = root.join("cache").join("library.db");
    users_in_wal(&db, &["Carol", "Dave"]);
    kill_mid_write(&db);
    let original = without_shm(data_trees(&root));

    let run = tool_in(&root, &["upgrade"]);
    assert!(run.status.success(), "stderr: {}", stderr_of(&run));
    assert!(is_v3(&root));
    assert_eq!(user_names(&db), ["Alice", "Bob", "Carol"]);
    assert_eq!(without_shm(backup_trees(&root)), original);
}

/// A gzip backup restores through the binary and round-trips; a plain
/// `.db` backup, as earlier builds wrote them, still restores; occupied
/// targets and newer backups refuse.
#[tokio::test]
async fn restore_round_trips_and_refuses() {
    use droppedneedle_kernel::db::{BackupKind, BackupService, CancelFlag};

    let root = scratch_dir("restore");
    let live = root.join("live.db");
    droppedneedle_kernel::db::migrate_file(&live, &droppedneedle_kernel::schema::CHAIN)
        .expect("schema migrates");
    live.exec(
        "INSERT INTO auth_users (id, display_name, role, created_at)
         VALUES ('restore-alice', 'Alice', 'admin', 1767225600000)",
        [],
    );

    let backup_dir = root.join("backups");
    let service = BackupService::new(
        &live,
        &backup_dir,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        false,
    );
    let taken = service
        .backup(BackupKind::Manual, None, &CancelFlag::never())
        .await
        .expect("backup runs");
    assert!(
        taken.path.to_string_lossy().ends_with(".db.gz"),
        "{}",
        taken.path.display()
    );

    // The binary restores into an empty directory.
    let target = root.join("restored");
    let status = Command::new(tool())
        .env_remove("LIBRARY_DB_PATH")
        .args(["restore", "--backup"])
        .arg(&taken.path)
        .args(["--target-dir"])
        .arg(&target)
        .output()
        .expect("tool runs");
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let summary: serde_json::Value =
        serde_json::from_slice(&status.stdout).expect("restore prints one JSON object");
    assert!(summary.get("restored").is_some());
    let name: String = target.join("library.db").one(
        "SELECT display_name FROM auth_users WHERE id = ?",
        rusqlite::params!["restore-alice"],
    );
    assert_eq!(name, "Alice");

    // Occupied targets refuse.
    let occupied = root.join("occupied");
    std::fs::create_dir_all(&occupied).expect("occupied dir");
    std::fs::write(occupied.join("something.db"), b"junk").expect("junk writes");
    let refused = droppedneedle_tool::tooling::restore::restore_backup(
        &taken.path,
        &occupied,
        "library.db",
        false,
    );
    assert!(
        matches!(
            refused,
            Err(droppedneedle_tool::tooling::restore::RestoreError::TargetNotEmpty(_))
        ),
        "occupied target refuses: {refused:?}"
    );

    // A folder with only lock files in it is empty: a server that booted
    // there leaves its lock file behind.
    let locked = root.join("locked");
    std::fs::create_dir_all(&locked).expect("locked dir");
    std::fs::write(locked.join("library.db.server.lock"), b"").expect("lock writes");
    droppedneedle_tool::tooling::restore::restore_backup(&taken.path, &locked, "library.db", false)
        .expect("restores beside a server lock file");

    // A plain backup with no manifest restores as it always did.
    let plain_dir = root.join("plain");
    std::fs::create_dir_all(&plain_dir).expect("plain dir");
    let plain = plain_dir.join("library-1-0.db");
    std::fs::copy(target.join("library.db"), &plain).expect("backup copies");
    droppedneedle_tool::tooling::restore::restore_backup(
        &plain,
        &root.join("from-plain"),
        "library.db",
        false,
    )
    .expect("a plain backup restores");
    let name: String = root.join("from-plain").join("library.db").one(
        "SELECT display_name FROM auth_users WHERE id = ?",
        rusqlite::params!["restore-alice"],
    );
    assert_eq!(name, "Alice");

    // A backup newer than the binary refuses without --allow-downgrade.
    let future = root.join("future.db");
    std::fs::copy(&plain, &future).expect("backup copies");
    future.exec("PRAGMA user_version = 9999", []);
    let too_new = droppedneedle_tool::tooling::restore::restore_backup(
        &future,
        &root.join("new1"),
        "library.db",
        false,
    );
    assert!(
        matches!(
            too_new,
            Err(
                droppedneedle_tool::tooling::restore::RestoreError::BackupTooNew { .. }
                    | droppedneedle_tool::tooling::restore::RestoreError::Refused(_)
            )
        ),
        "newer backup refuses: {too_new:?}"
    );
    let allowed = droppedneedle_tool::tooling::restore::restore_backup(
        &future,
        &root.join("new2"),
        "library.db",
        true,
    )
    .expect("allow-downgrade restores");
    assert_eq!(allowed.user_version, 9999);
}

/// The covers-debug route serves with the flag, 404s without it, and never
/// appears in the OpenAPI document.
#[tokio::test]
async fn covers_debug_is_dev_only() {
    use axum::http::StatusCode;
    use droppedneedle_kernel::config::AppConfig;

    let flagged =
        common::TestApp::start_configured("covers-debug", AppConfig::with_tooling_routes).await;
    let mbid = uuid::Uuid::new_v4().to_string();
    let uri = format!("/__tooling__/covers/debug/artist/{mbid}");
    let (status, _, body) = flagged.raw("GET", &uri, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let debug: serde_json::Value = serde_json::from_slice(&body).expect("debug parses");
    assert_eq!(
        debug.get("is_valid_mbid"),
        Some(&serde_json::Value::Bool(true))
    );
    assert!(debug.get("recommendation").is_some());
    assert_eq!(
        debug
            .get("sizes")
            .and_then(|sizes| sizes.as_array())
            .map(Vec::len),
        Some(2)
    );

    let (status, _, body) = flagged
        .raw("GET", "/__tooling__/covers/debug/artist/nope", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let debug: serde_json::Value = serde_json::from_slice(&body).expect("debug parses");
    assert_eq!(
        debug.get("is_valid_mbid"),
        Some(&serde_json::Value::Bool(false))
    );

    let prod_like = common::TestApp::start("covers-debug-off").await;
    let (status, _, _) = prod_like.raw("GET", &uri, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    use utoipa::OpenApi as _;
    let openapi =
        serde_json::to_string(&droppedneedle::docs::ApiDoc::openapi()).expect("openapi renders");
    assert!(
        !openapi.contains("__tooling__"),
        "tooling stays out of the API contract"
    );
}
