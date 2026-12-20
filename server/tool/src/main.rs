//! Offline tooling: upgrade, export, validate, import, dry-run, restore,
//! recovery-code, reset-key, public-address, content-security-policy.
//!
//! Thin operator surface over the migration engines:
//! [`upgrade`](droppedneedle_tool::tooling::upgrade) turns a v2 data directory
//! into a v3 one in place, [`export`](droppedneedle_tool::export) builds sealed
//! envelopes from a v2 instance, [`import`](droppedneedle_tool::import)
//! validates and applies them, and
//! [`restore`](droppedneedle_tool::tooling::restore) revives server backups.
//! [`recovery-code`](droppedneedle_tool::tooling::recovery_code) lets a
//! locked-out admin reset a password; its stdout is the code and nothing
//! else.
//! [`public-address`](droppedneedle_tool::tooling::host_settings) states the
//! address the web UI is opened at, for an admin whose saves are refused,
//! and `content-security-policy` chooses how that policy is sent, for an
//! admin whose browser shows a blank page under it.
//! Everything is file plus SQLite; nothing here touches the network.
//!
//! The operator passphrase never travels as a CLI argument: it comes from
//! `--passphrase-file` or from stdin (first line). `upgrade` makes its own
//! and keeps it in memory. Import and dry-run print exactly one JSON
//! report object to stdout.
//!
//! Ordering note: import and dry-run migrate the target schema and probe
//! the write lock before the pipeline decides anything, so a refused run
//! (bad passphrase, invalid file) can still create or migrate the target
//! database file. Zero writes means zero import writes: no entities, no
//! config, no audit row.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Display;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use droppedneedle_kernel::config::AppConfig;
use droppedneedle_kernel::data_dirs::{DataDirs, Layout, detect, refuse_unfinished_restore};
use droppedneedle_kernel::db::datalock::DataLock;
use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_kernel::runtime_config::sections::ContentSecurityPolicyMode;
use droppedneedle_kernel::upgrade_progress::{
    self as lines, Address, BackupFolders, CheckResult, Code, Event, FailedLine, Finished,
    FoundLayout, Line, Outcome, ProgressLine, StepId, StepLine, V2Files,
};
use droppedneedle_tool::export::callbacks::{CALLBACKS_CHANGED_FLAG, check_callbacks};
use droppedneedle_tool::export::v2dir::{V2Dirs, resolve_db_path};
use droppedneedle_tool::export::{ExportRequest, LeftBehind, export_v2_to_file};
use droppedneedle_tool::r#import::ExitCode;
use droppedneedle_tool::tooling::host_settings;
use droppedneedle_tool::tooling::recovery_code;
use droppedneedle_tool::tooling::reset_key;
use droppedneedle_tool::tooling::upgrade::{
    self, FreshStart, OfflineImport, Step, Summary, UpgradeError, UpgradeRequest, Upgraded,
};
use serde::Deserialize as _;

/// Usage text, printed for `help` and on bad invocations.
const USAGE: &str = "\
droppedneedle-tool: offline tooling for a DroppedNeedle data directory

Usage:
  droppedneedle-tool upgrade [--no-backup] [--callbacks-changed] [--v2-commit <tag>]
      [--progress json]
  droppedneedle-tool upgrade --check [--callbacks-changed] [--v2-commit <tag>]
      [--progress json]
  droppedneedle-tool upgrade --fresh --yes [--progress json]
  droppedneedle-tool upgrade --undo --yes [--progress json]
  droppedneedle-tool remove-v2-backup
  droppedneedle-tool export --v2-root <dir> --out <file> [--db <path>]
      [--v2-commit <sha>] [--passphrase-file <file>] [--callbacks-changed]
  droppedneedle-tool validate <file> [--v2-root <dir>] [--passphrase-file <file>]
  droppedneedle-tool import --file <export> --db <v3.db> --config-dir <dir>
      [--cache-dir <dir>] [--passphrase-file <file>] [--v2-config <config.json>]
  droppedneedle-tool dry-run --file <export> --db <v3.db> --config-dir <dir>
      [--cache-dir <dir>] [--passphrase-file <file>] [--v2-config <config.json>]
  droppedneedle-tool restore --backup <file> --target-dir <dir> [--allow-downgrade]
  droppedneedle-tool recovery-code [--] <username>
  droppedneedle-tool recovery-code --list-admins
  droppedneedle-tool reset-key --yes
  droppedneedle-tool public-address <address>...
  droppedneedle-tool public-address --show | --clear
  droppedneedle-tool content-security-policy enforce | report-only | off

upgrade turns the v2 data in the server's config and cache folders into
v3 data, in place. Stop the server first. The v2 files are kept in a
v2-backup folder inside each of the two, unless --no-backup. It finds the
folders the way the server does (/app/config and /app/cache unless the
environment says otherwise). upgrade --undo --yes deletes everything in
the two folders except the v2-backup folders, then puts the v2 files back.
remove-v2-backup deletes the kept v2 files.

upgrade --check runs every check the upgrade runs before it moves anything,
exports to count what would move, and checks that export as the import
would. It leaves the v2 files as they are: its export goes in the cache
folder's .upgrade-check folder and is deleted again. It exits 1 while
something must be fixed first and 3 while the upgrade would stop on
callback addresses. upgrade --fresh --yes moves the v2 files into the
v2-backup folders as the upgrade does and imports nothing, so v3 starts
empty; upgrade --undo --yes goes back. With --progress json
these commands write one JSON object a line to stdout, and their other text
to stderr.

When v2 uses single sign-on, Spotify playlist import or MusicBrainz
contributions, the addresses those services call back on change. upgrade
and export then list each one and stop with exit code 3, changing nothing.
Change them, then run again with --callbacks-changed.

restore copies a server backup into an empty folder under the database
file name the server uses (library.db, or the name LIBRARY_DB_PATH gives),
with the undo copies it names in undo/ beside it (read from the undo
folder next to the backup). It never replaces a file, and refuses a folder
holding anything it cannot read. The settings come with the database.
Keep the instance's config/data_enc.key with it: without that key, stored
passwords and API keys cannot be read.

The passphrase comes from --passphrase-file or stdin, never from argv.
Export writes <file> plus <name>.bundle.sqlite beside it; keep the two
together. Import and dry-run print exactly one JSON report to stdout.
--cache-dir defaults to the folder holding --db.

recovery-code prints a one-time password recovery code for an account.
droppedneedle-tool recovery-code --help says how to use it.

reset-key gives an instance whose config/data_enc.key is lost for good a
new key, clearing every stored password and API key; scrobble-server
tokens then read as unreadable and clear on the next delivery run.
droppedneedle-tool reset-key --help says what it clears and changes.

public-address states the address the web UI is opened at, for when every
save is answered \"Origin not allowed\".
droppedneedle-tool public-address --help says how to use it.

content-security-policy chooses how the web UI's content-security policy
is sent, for when the web UI shows a blank page.
droppedneedle-tool content-security-policy --help says how to use it.
";

/// Help for `content-security-policy`, printed without touching the data
/// directory.
const CONTENT_SECURITY_POLICY_HELP: &str = "\
Usage:
  droppedneedle-tool content-security-policy enforce
  droppedneedle-tool content-security-policy report-only
  droppedneedle-tool content-security-policy off

Chooses how the web UI's content-security policy is sent. It is the
Content-security policy setting on the Security tab, for an admin who
cannot reach that tab: a reverse proxy that rewrites the page (an injected
script, a script optimiser) can leave the web UI blank while the policy is
enforced. Stop the server first, run it, then start the server.

enforce      the browser refuses what the policy does not allow
report-only  the browser lists in its console what the policy would refuse
             and refuses nothing
off          no policy is sent

It finds the data the way upgrade does. Settings live in the database: on
an instance this version has not started yet, it first copies in the old
config/config.json, as the server's first start would.
";

/// Help for `public-address`, printed without touching the data directory.
const PUBLIC_ADDRESS_HELP: &str = "\
Usage:
  droppedneedle-tool public-address <address>...
  droppedneedle-tool public-address --show
  droppedneedle-tool public-address --clear

States the address the web UI is opened at, for when a reverse proxy leaves
the server with the wrong idea of its own address and every save is
answered \"Origin not allowed\". It is the Public address setting on the
Security tab, for an admin who cannot save it there. Stop the server first,
run it, then start the server.

<address> is what the browser's address bar shows, up to the host and port:
https://music.example.com or http://192.168.1.5:8688. No path, not even the
base path. Give up to eight; together they replace the saved list. Only list
addresses at which this DroppedNeedle opens: a page at a listed address can
make changes as whoever is signed in.

--show prints the saved list, one address a line. --clear empties it.

It finds the data the way upgrade does. Settings live in the database: on
an instance this version has not started yet, even --show first copies in
the old config/config.json, as the server's first start would.
";

/// Help for `recovery-code`, printed without touching the data directory.
const RECOVERY_CODE_HELP: &str = "\
Usage:
  droppedneedle-tool recovery-code [--] <username>
  droppedneedle-tool recovery-code --list-admins

Prints a one-time password recovery code for an account, for when nobody
can sign in to make one. Stop the server first, run it, start the server,
then enter the username, the code and a new password on the Forgot
password page within 15 minutes. An account that only signs in through
single sign-on, Plex or Jellyfin gets its first password this way and
keeps its other sign-in. If the server runs with ALLOW_PASSWORD_LOGIN=false,
start it with ALLOW_PASSWORD_LOGIN=true, or the code cannot be used.

<username> is the DroppedNeedle username; --list-admins prints the admin
usernames. Put -- before a username that starts with a dash.

It finds the data the way upgrade does and opens the database the way a
server start does, so a database from an older version is backed up and
migrated first. Whoever holds the code can take over that account.
";

/// Help for `reset-key`, printed without touching the data directory.
const RESET_KEY_HELP: &str = "\
Usage:
  droppedneedle-tool reset-key --yes

For when the server refuses to start because config/data_enc.key is missing
or does not belong to the database, and the right key is lost for good.
First try to put back the data_enc.key saved with the database. This
command cannot bring back what the old key sealed: it clears it.

It mints a new key and clears every stored password and API key: the
download client, indexer, Lidarr, single sign-on, Spotify and plugin
secrets in Settings, every app password, and every user's link to Plex,
Jellyfin, Navidrome, Spotify, ListenBrainz and Last.fm. A scrobble server
token sealed under the old key reads as unreadable and is cleared on the
next delivery run, never sent. It prints which settings it cleared, never
their values. The old key is kept as config/data_enc.key.old (or .old.1,
.old.2), which still opens backups made before the reset.

It replaces a lost key and does not change the Jellyfin ids of what you
already have: stored album and artist ids survive the reset, and only items
added afterwards get ids under the new key. Subsonic picture links,
corrections links and transcode links made before stop opening.

It refuses, changing nothing, while the key file belongs to the database.
Stop the server first. It finds the data the way upgrade does.
";

/// Flags that take no value.
const BARE_FLAGS: &[&str] = &[
    "--allow-downgrade",
    CALLBACKS_CHANGED_FLAG,
    "--check",
    "--fresh",
    "--no-backup",
    "--undo",
    "--yes",
];

/// How a command failed, and the exit code that says so.
enum Failure {
    /// It failed: exit code 1.
    Failed(String),
    /// It was called wrongly: exit code 2.
    Usage(String),
    /// It stopped on purpose until the operator acts: exit code 3.
    Stopped(String),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl Failure {
    fn message(&self) -> &str {
        match self {
            Self::Failed(message) | Self::Usage(message) | Self::Stopped(message) => message,
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let outcome = match command {
        "upgrade" => run_upgrade(&args[1..]),
        "remove-v2-backup" => run_remove_backup(&args[1..]).map_err(Failure::from),
        "export" => run_export(&args[1..]),
        "validate" => run_validate(&args[1..]).map_err(Failure::from),
        "import" => run_import_cmd(&args[1..], false).map_err(Failure::from),
        "dry-run" => run_import_cmd(&args[1..], true).map_err(Failure::from),
        "restore" => run_restore(&args[1..]).map_err(Failure::from),
        "recovery-code" => run_recovery_code(&args[1..]).map_err(Failure::from),
        "reset-key" => run_reset_key(&args[1..]).map_err(Failure::from),
        "public-address" => run_public_address(&args[1..]).map_err(Failure::from),
        "content-security-policy" => run_content_security_policy(&args[1..]).map_err(Failure::from),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            return;
        }
        unknown => {
            eprintln!("unknown command {unknown:?}\n{USAGE}");
            std::process::exit(2);
        }
    };
    let code = match &outcome {
        Ok(()) => return,
        Err(Failure::Failed(_)) => 1,
        Err(Failure::Usage(_)) => 2,
        Err(Failure::Stopped(_)) => 3,
    };
    if let Err(failure) = outcome {
        eprintln!("{}", failure.message());
    }
    std::process::exit(code);
}

/// One parsed `--flag value` pair walk. Returns the value for `flag`, or an
/// error naming the missing flag.
fn flag_value(args: &[String], flag: &str) -> Result<Option<String>, String> {
    let mut index = 0;
    while index < args.len() {
        if args[index] == flag {
            return args
                .get(index + 1)
                .cloned()
                .map(Some)
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"));
        }
        index += 1;
    }
    Ok(None)
}

/// Required `--flag value`.
fn required_flag(args: &[String], flag: &str) -> Result<String, String> {
    match flag_value(args, flag)? {
        Some(value) => Ok(value),
        None => Err(format!("missing required {flag}\n{USAGE}")),
    }
}

/// True when the bare `flag` is present.
fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| arg == flag)
}

/// Reject anything that is not a known flag or its value. `positional`
/// allows one trailing non-flag argument (the validate file).
fn check_flags(args: &[String], known: &[&str], positional: bool) -> Result<(), String> {
    let mut index = 0;
    let mut positionals = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if known.contains(&arg) {
            if BARE_FLAGS.contains(&arg) {
                index += 1;
            } else {
                index += 2;
            }
            continue;
        }
        if arg.starts_with("--") {
            return Err(format!("unknown flag {arg:?}\n{USAGE}"));
        }
        positionals += 1;
        index += 1;
    }
    if !positional && positionals > 0 || positional && positionals > 1 {
        return Err(format!("unexpected argument\n{USAGE}"));
    }
    Ok(())
}

/// Read the operator passphrase: `--passphrase-file`, else the first stdin
/// line. Never from argv.
fn read_passphrase(args: &[String]) -> Result<Secret, String> {
    if let Some(path) = flag_value(args, "--passphrase-file")? {
        let text = std::fs::read_to_string(&path).map_err(|_| format!("cannot read {path}"))?;
        return Ok(Secret::new(text.trim_end_matches(['\r', '\n']).to_owned()));
    }
    use std::io::BufRead as _;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|_| "cannot read passphrase from stdin".to_owned())?;
    Ok(Secret::new(line.trim_end_matches(['\r', '\n']).to_owned()))
}

/// `export --v2-root <dir> --out <file> [...]`. Like the upgrade, it stops
/// while callback addresses change and `--callbacks-changed` is absent.
fn run_export(args: &[String]) -> Result<(), Failure> {
    check_flags(
        args,
        &[
            "--v2-root",
            "--out",
            "--db",
            "--v2-commit",
            "--passphrase-file",
            CALLBACKS_CHANGED_FLAG,
        ],
        false,
    )?;
    let v2 = V2Dirs::under_root(std::path::Path::new(&required_flag(args, "--v2-root")?));
    let db_path = flag_value(args, "--db")?.map(PathBuf::from);
    let out = required_flag(args, "--out")?;
    let config = AppConfig::load().map_err(|error| {
        format!(
            "{error}\nexport reads v3's deployment settings from the environment, for the \
             base path in the addresses it lists. Fix that variable or leave it unset."
        )
    })?;
    let callbacks = check_callbacks(
        &v2.config_dir,
        &resolve_db_path(&v2.cache_dir, db_path.as_deref()),
        &config.base_path,
        &config.temp_dir,
    )
    .map_err(|error| format!("{}: {error}", error.code()))?;
    let acknowledged = has_flag(args, CALLBACKS_CHANGED_FLAG);
    if callbacks.stops(acknowledged) {
        return Err(Failure::Stopped(
            callbacks.stop_message("export", acknowledged),
        ));
    }
    if !callbacks.is_empty() {
        eprintln!("{}\n", callbacks.acknowledged_message());
    }
    let request = ExportRequest {
        v2,
        db_path,
        passphrase: read_passphrase(args)?,
        exported_at: None,
        v2_commit: flag_value(args, "--v2-commit")?,
    };
    export_v2_to_file(&request, PathBuf::from(&out).as_path())
        .map_err(|error| format!("{}: {error}", error.code()))?;
    println!("wrote {out}");
    Ok(())
}

/// `validate <file> [--v2-root <dir>] [--passphrase-file <file>]`. With a
/// passphrase the content digest is checked before anything else.
fn run_validate(args: &[String]) -> Result<(), String> {
    check_flags(args, &["--v2-root", "--passphrase-file"], true)?;
    // Positional file: skip flag values so a flag's value never misreads.
    let mut file: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--v2-root" || args[index] == "--passphrase-file" {
            index += 2;
            continue;
        }
        file = Some(args[index].clone());
        index += 1;
    }
    let file = file.ok_or_else(|| format!("validate needs an export file\n{USAGE}"))?;
    // The same parse path the pipeline takes: lenient envelope parse, then
    // the validator owns every structural and semantic decision. Validate
    // and import agree by construction, and each finding prints once under
    // its stable validator code.
    let bytes = std::fs::read(&file).map_err(|_| format!("cannot read {file}"))?;
    let parsed = droppedneedle_tool::r#import::ExportFile::parse(&bytes)
        .map_err(|error| error.to_string())?;
    if flag_value(args, "--passphrase-file")?.is_some() {
        let passphrase = read_passphrase(args)?;
        droppedneedle_tool::r#import::verify_content_digest(
            &parsed.root,
            &parsed.envelope,
            passphrase.expose(),
        )
        .map_err(|error| {
            format!(
                "{}: {error} (wrong passphrase or modified file)",
                error.code()
            )
        })?;
    }
    let mut report = droppedneedle_tool::r#import::validate_export(&parsed.root);
    if report.valid() {
        let folder = folder_of(std::path::Path::new(&file));
        report
            .errors
            .extend(droppedneedle_tool::r#import::check_attachments(
                &parsed.root,
                &folder,
            ));
    }
    for issue in &report.warnings {
        println!(
            "warning {} at {}: {}",
            issue.code, issue.path, issue.message
        );
    }
    print_left_behind(&parsed.root);
    print_notes(&parsed.root);
    if let Some(v2_root) = flag_value(args, "--v2-root")? {
        let instance_id = parsed
            .root
            .get("instance_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        check_instance_match(instance_id, &v2_root)?;
    }
    if report.valid() {
        println!("valid: {} warning(s)", report.warnings.len());
        Ok(())
    } else {
        for issue in &report.errors {
            println!("error {} at {}: {}", issue.code, issue.path, issue.message);
        }
        Err(format!("invalid: {} error(s)", report.errors.len()))
    }
}

/// Print the export's notes, one line each.
fn print_notes(root: &serde_json::Value) {
    let notes = root
        .get("notes")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str);
    for note in notes {
        println!("note: {note}");
    }
}

/// Print what the export leaves behind in v2, one line per entry.
fn print_left_behind(root: &serde_json::Value) {
    let Some(items) = root
        .get("left_behind")
        .and_then(serde_json::Value::as_array)
    else {
        return;
    };
    if items.is_empty() {
        return;
    }
    println!("left behind in v2 (not carried to v3):");
    for item in items {
        if let Ok(item) = LeftBehind::deserialize(item) {
            println!("  {}", item.line());
        }
    }
}

/// Optional `--v2-root` cross-check: the file must name the instance it was
/// exported from.
fn check_instance_match(export_instance: &str, v2_root: &str) -> Result<(), String> {
    let dirs = V2Dirs::under_root(std::path::Path::new(v2_root));
    let config = droppedneedle_tool::export::v2dir::read_config(&dirs.config_dir)
        .map_err(|error| format!("{}: {error}", error.code()))?;
    let v2_instance = config
        .get("instance_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if v2_instance == export_instance {
        Ok(())
    } else {
        Err(format!(
            "INSTANCE_MISMATCH: export names {export_instance:?} but {v2_root} holds {v2_instance:?}"
        ))
    }
}

/// `import` / `dry-run --file <export> --db <v3.db> --config-dir <dir> [...]`.
/// Prints exactly one JSON report to stdout.
fn run_import_cmd(args: &[String], dry_run: bool) -> Result<(), String> {
    check_flags(
        args,
        &[
            "--file",
            "--db",
            "--config-dir",
            "--cache-dir",
            "--passphrase-file",
            "--v2-config",
        ],
        false,
    )?;
    let export_path = required_flag(args, "--file")?;
    let db_path = PathBuf::from(required_flag(args, "--db")?);
    let config_dir = PathBuf::from(required_flag(args, "--config-dir")?);
    // The bundle sits beside the export file; avatars land in the v3
    // cache folder, which holds the database unless told otherwise.
    let attachments_dir = folder_of(std::path::Path::new(&export_path));
    let cache_dir = match flag_value(args, "--cache-dir")? {
        Some(dir) => PathBuf::from(dir),
        None => folder_of(&db_path),
    };
    let export_bytes =
        std::fs::read(&export_path).map_err(|_| format!("cannot read {export_path}"))?;
    let passphrase = read_passphrase(args)?;
    let v2_config = flag_value(args, "--v2-config")?.map(PathBuf::from);
    let runtime = new_runtime()?;
    let verb = if dry_run { "dry-run" } else { "import" };
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create database dir: {error}"))?;
    }
    // Held for the whole run: a server holding its shared lock refuses
    // the import, and a server cannot start until the import ends.
    let data_lock = DataLock::exclusive(&db_path)
        .map_err(|error| format!("{error} (stop the server before importing)"))?;
    refuse_unfinished_restore(&db_path).map_err(|error| error.to_string())?;
    let report = runtime
        .block_on(upgrade::run_offline_import(
            &data_lock,
            OfflineImport {
                export_bytes,
                passphrase,
                db_path,
                config_dir,
                cache_dir,
                attachments_dir,
                v2_config,
                dry_run,
                fault_before_commit: false,
            },
        ))
        .map_err(|error| error.to_string())?;
    println!("{}", report.to_json());
    match report.exit.code {
        ExitCode::Ok | ExitCode::OkWithDrops => Ok(()),
        _ => Err(format!("{verb} failed (see report above)")),
    }
}

/// The folder holding `path`; `.` for a bare file name.
fn folder_of(path: &std::path::Path) -> PathBuf {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), std::path::Path::to_path_buf)
}

/// The single-threaded runtime the import pipeline runs on.
fn new_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start runtime: {error}"))
}

/// The config and cache folders the server would use, from the same
/// environment.
fn data_dirs() -> Result<DataDirs, String> {
    AppConfig::load()
        .map(|config| DataDirs::from_config(&config))
        .map_err(|error| error.to_string())
}

/// How long a step's `progress` lines wait for each other.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// Where an upgrade command reports. Its text goes to stdout, or to stderr
/// with `--progress json`, where stdout carries only the JSON lines. The
/// step text goes to stderr either way.
struct Progress {
    json: bool,
    /// The step under way, its total, and when its last progress line went
    /// out.
    step: Option<(StepId, Option<u64>, Option<Instant>)>,
    /// The run started moving v2 files.
    moved: bool,
}

impl Progress {
    fn new(json: bool) -> Self {
        Self {
            json,
            step: None,
            moved: false,
        }
    }

    /// One line of text.
    fn say(&self, text: impl Display) {
        if self.json {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
    }

    /// One JSON line, with `--progress json`.
    fn line(&self, event: Event) {
        if !self.json {
            return;
        }
        match serde_json::to_string(&Line::new(event)) {
            Ok(text) => println!("{text}"),
            Err(error) => eprintln!("cannot write a progress line: {error}"),
        }
    }

    fn step(&mut self, step: Step<'_>) {
        print_step(step);
        let folders = Some(upgrade::DATA_FOLDERS);
        let (id, total) = match step {
            Step::Recovering => (StepId::Recover, folders),
            Step::MovingAside => (StepId::MoveAside, folders),
            Step::Exporting => (StepId::Export, None),
            Step::OrphansRemoved(_) => (StepId::ExportAgain, None),
            Step::DryRun => (StepId::DryRun, None),
            Step::Importing => (StepId::Import, None),
            Step::RemovingBackup => (StepId::RemoveBackup, None),
            Step::RollingBack => (StepId::RollBack, folders),
            Step::Undoing => (StepId::Undo, folders),
            Step::CallbacksAcknowledged(_) => return,
            Step::FolderDone(done) => return self.progress(done),
        };
        self.moved |= matches!(
            step,
            Step::Recovering | Step::MovingAside | Step::RollingBack | Step::Undoing
        );
        self.step = Some((id, total, None));
        self.line(Event::Step(StepLine {
            step: id,
            label: id.label().to_owned(),
            total,
        }));
    }

    /// A progress line for the current step, at most about four a second.
    /// The one that reaches the total always goes out.
    fn progress(&mut self, done: u64) {
        let Some((step, total, last)) = self.step else {
            return;
        };
        let now = Instant::now();
        if last.is_some_and(|at| now.duration_since(at) < PROGRESS_EVERY) && Some(done) != total {
            return;
        }
        self.step = Some((step, total, Some(now)));
        self.line(Event::Progress(ProgressLine { step, done }));
    }

    /// Where the v2 files are after the run failed, as the folders show it:
    /// a run can fail on a folder an earlier run left with v2 in its backup
    /// before it moves anything itself.
    fn v2_files(&self, dirs: &DataDirs) -> V2Files {
        let backup = [dirs.config_backup(), dirs.cache_backup()]
            .iter()
            .any(|folder| std::fs::symlink_metadata(folder).is_ok());
        match detect(dirs) {
            Layout::V2 if self.moved => V2Files::PutBack,
            Layout::V2 => V2Files::Untouched,
            Layout::Interrupted => V2Files::InBackup,
            _ if backup => V2Files::InBackup,
            _ => V2Files::Untouched,
        }
    }
}

/// A failed upgrade command: its exit, and for `--progress json` the code
/// and the place of the v2 files its `failed` line gives. No `failed` line
/// is written without a code: the check's own line says why it exits so.
struct UpgradeFailed {
    failure: Failure,
    code: Option<Code>,
    v2_files: V2Files,
}

impl UpgradeFailed {
    /// A failure before anything changed.
    fn untouched(failure: Failure, code: Code) -> Self {
        Self {
            failure,
            code: Some(code),
            v2_files: V2Files::Untouched,
        }
    }
}

/// `upgrade [--no-backup] [--callbacks-changed] [--v2-commit <tag>]`,
/// `upgrade --check [--callbacks-changed]`, `upgrade --fresh --yes` or
/// `upgrade --undo --yes`, each with `[--progress json]`.
fn run_upgrade(args: &[String]) -> Result<(), Failure> {
    let json = match flag_value(args, "--progress")
        .map_err(Failure::Usage)?
        .as_deref()
    {
        None => false,
        Some("json") => true,
        Some(other) => {
            return Err(Failure::Usage(format!(
                "--progress takes json, not {other:?}\n{USAGE}"
            )));
        }
    };
    let mut out = Progress::new(json);
    let outcome = upgrade_command(args, &mut out);
    outcome.map_err(|failed| {
        if let Some(code) = failed.code {
            out.line(Event::Failed(FailedLine {
                code,
                message: failed.failure.message().to_owned(),
                v2_files: failed.v2_files,
            }));
        }
        failed.failure
    })
}

fn upgrade_command(args: &[String], out: &mut Progress) -> Result<(), UpgradeFailed> {
    let refused = |message: String| UpgradeFailed::untouched(Failure::Failed(message), Code::Usage);
    check_flags(
        args,
        &[
            "--check",
            "--fresh",
            "--no-backup",
            "--progress",
            "--undo",
            "--v2-commit",
            "--yes",
            CALLBACKS_CHANGED_FLAG,
        ],
        false,
    )
    .map_err(refused)?;
    let (check, fresh, undo) = (
        has_flag(args, "--check"),
        has_flag(args, "--fresh"),
        has_flag(args, "--undo"),
    );
    let (yes, no_backup) = (has_flag(args, "--yes"), has_flag(args, "--no-backup"));
    let v2_commit = flag_value(args, "--v2-commit").map_err(refused)?;
    let callbacks_changed = has_flag(args, CALLBACKS_CHANGED_FLAG);
    let upgrade_flags = no_backup || v2_commit.is_some() || callbacks_changed;
    let misuse = if usize::from(check) + usize::from(fresh) + usize::from(undo) > 1 {
        Some("--check, --fresh and --undo go one at a time")
    } else if fresh && no_backup {
        Some("--fresh never deletes the v2 files, so it takes no --no-backup")
    } else if (undo || fresh) && upgrade_flags {
        Some("--undo and --fresh take only --yes")
    } else if yes && !(undo || fresh) {
        Some("--yes goes only with --undo or --fresh")
    } else if check && no_backup {
        Some("--check takes no --no-backup")
    } else {
        None
    };
    if let Some(misuse) = misuse {
        return Err(UpgradeFailed::untouched(
            Failure::Usage(format!("{misuse}\n{USAGE}")),
            Code::Usage,
        ));
    }
    let config = AppConfig::load().map_err(|error| {
        UpgradeFailed::untouched(Failure::Failed(error.to_string()), Code::EnvironmentInvalid)
    })?;
    let dirs = DataDirs::from_config(&config);
    if undo {
        return run_undo(&dirs, yes, out);
    }
    if fresh {
        return run_fresh(&dirs, yes, out);
    }
    let request = UpgradeRequest {
        dirs,
        keep_backup: !no_backup,
        v2_commit,
        base_path: config.base_path,
        callbacks_changed,
        fault: None,
    };
    if check {
        return run_check(&request, out);
    }
    let runtime = new_runtime()
        .map_err(|message| UpgradeFailed::untouched(Failure::Failed(message), Code::Internal))?;
    let outcome = runtime.block_on(upgrade::run(&request, &mut |step| out.step(step)));
    let outcome = outcome.map_err(|error| UpgradeFailed {
        failure: match &error {
            stopped @ UpgradeError::CallbacksToChange { .. } => {
                Failure::Stopped(stopped.to_string())
            }
            other => Failure::Failed(upgrade_failure(other)),
        },
        code: Some(error.code()),
        v2_files: out.v2_files(&request.dirs),
    })?;
    match outcome {
        Upgraded::NothingToDo(layout) => nothing_to_do(out, &request.dirs, &layout),
        Upgraded::Done(done) => {
            let summary = summary_of(&request.dirs, &done);
            print_summary(out, &request.dirs, &summary, done.backup_kept);
            out.line(Event::Result(Finished {
                outcome: Outcome::Upgraded,
                backup: done.backup_kept.then(|| backup_folders(&request.dirs)),
                summary: Some(summary),
            }));
        }
    }
    Ok(())
}

/// One progress line per step, on stderr so stdout stays the summary.
fn print_step(step: Step<'_>) {
    match step {
        Step::Recovering => {
            eprintln!("An earlier upgrade did not finish. Putting the v2 files back first.");
        }
        Step::CallbacksAcknowledged(check) => eprintln!("{}\n", check.acknowledged_message()),
        Step::MovingAside => eprintln!("Moving the v2 files into the v2-backup folders."),
        Step::Exporting => eprintln!("Exporting from v2."),
        Step::OrphansRemoved(count) => eprintln!(
            "Removed {count} follows and approvals of deleted users from the v2 database. \
             Exporting again."
        ),
        Step::DryRun => eprintln!("Checking the import with a dry run."),
        Step::Importing => eprintln!("Importing into v3."),
        Step::RollingBack => eprintln!("The upgrade failed. Putting the v2 files back."),
        Step::RemovingBackup | Step::Undoing | Step::FolderDone(_) => {}
    }
}

/// The failure as text. A failed import adds the errors its report lists.
fn upgrade_failure(error: &UpgradeError) -> String {
    let mut text = format!("upgrade failed: {error}");
    let failed_import = match error {
        UpgradeError::RollbackFailed { cause, .. } => cause.as_ref(),
        other => other,
    };
    if let UpgradeError::ImportFailed { report, .. } = failed_import {
        let errors: Vec<_> = report
            .items
            .iter()
            .filter(|item| item.outcome == "error")
            .collect();
        for item in errors.iter().take(upgrade::LISTED) {
            text.push_str(&format!(
                "\n  {} {}: {}",
                item.entity, item.key, item.detail
            ));
        }
        if errors.len() > upgrade::LISTED {
            text.push_str(&format!("\n  and {} more", errors.len() - upgrade::LISTED));
        }
    }
    text
}

/// What an upgrade or a fresh start found nothing to do on.
fn nothing_to_do(out: &Progress, dirs: &DataDirs, layout: &Layout) {
    let outcome = if *layout == Layout::V3 {
        out.say("This data directory is already on v3. Nothing to do.");
        Outcome::AlreadyV3
    } else {
        out.say(format!(
            "No v2 data in {} and {}. Nothing to do.",
            dirs.config_dir.display(),
            dirs.cache_dir.display()
        ));
        Outcome::NoV2Data
    };
    out.line(Event::Result(Finished {
        outcome,
        backup: None,
        summary: None,
    }));
}

fn backup_folders(dirs: &DataDirs) -> BackupFolders {
    BackupFolders {
        config: dirs.config_backup().display().to_string(),
        cache: dirs.cache_backup().display().to_string(),
    }
}

/// What the upgrade moved and left, from its report.
fn summary_of(dirs: &DataDirs, done: &Summary) -> lines::Summary {
    let report = &done.report;
    lines::Summary {
        moved: report
            .entities
            .iter()
            .filter(|(_, counts)| counts.imported > 0)
            .map(|(name, counts)| (name.clone(), counts.imported))
            .collect(),
        needs_attention: report
            .entities
            .values()
            .map(|counts| {
                counts.conflict_kept_existing
                    + counts.dropped_unknown_user
                    + counts.dropped_invalid
                    + counts.nulled_field
                    + counts.error
            })
            .sum(),
        orphans_removed: u64::try_from(done.orphans_removed).unwrap_or(u64::MAX),
        left_behind: report.left_behind.iter().map(LeftBehind::line).collect(),
        notes: report.notes.clone(),
        settings_defaulted: report.settings_defaulted.clone(),
        report: dirs.report_file().display().to_string(),
    }
}

/// What the upgrade moved, what it left, and where the v2 files are now.
fn print_summary(out: &Progress, dirs: &DataDirs, summary: &lines::Summary, backup_kept: bool) {
    out.say("Upgrade complete. This data directory is now on v3.");
    if !summary.moved.is_empty() {
        out.say("\nMoved to v3:");
        for (name, imported) in &summary.moved {
            out.say(format!("  {}: {imported}", name.replace('_', " ")));
        }
    }
    if summary.needs_attention > 0 {
        out.say(format!(
            "\n{} record(s) were left out or changed on the way. The report lists each.",
            summary.needs_attention
        ));
    }
    if summary.orphans_removed > 0 {
        out.say(format!(
            "\nRemoved {} follows and approvals that belonged to deleted users.",
            summary.orphans_removed
        ));
    }
    if !summary.left_behind.is_empty() {
        out.say("\nLeft behind in v2 (not carried to v3):");
        for line in &summary.left_behind {
            out.say(format!("  {line}"));
        }
    }
    if !summary.notes.is_empty() {
        out.say("\nWorth a look:");
        for note in &summary.notes {
            out.say(format!("  {note}"));
        }
    }
    if !summary.settings_defaulted.is_empty() {
        out.say(format!(
            "\nSettings v2 had nothing saved for, now at v3 defaults:\n  {}",
            summary.settings_defaulted.join(", ")
        ));
    }

    if backup_kept {
        out.say(format!(
            "\nYour v2 files are kept in:\n  {}\n  {}",
            dirs.config_backup().display(),
            dirs.cache_backup().display()
        ));
        out.say("Remove them once you are happy with v3:  droppedneedle-tool remove-v2-backup");
        out.say("Go back to v2:                           droppedneedle-tool upgrade --undo --yes");
    } else {
        out.say("\nThe v2 files were deleted, as asked with --no-backup.");
    }
    out.say(format!("\nFull report: {}", summary.report));
    out.say("Start the server now.");
}

/// `upgrade --check`: what the upgrade would find, changing nothing. It
/// exits the way the upgrade would stop: 1 for a blocker, 3 for addresses
/// not yet acknowledged or an admin nobody could get back in, else 0.
fn run_check(request: &UpgradeRequest, out: &mut Progress) -> Result<(), UpgradeFailed> {
    let result = upgrade::check(request);
    print_check(out, &request.dirs, &result, request.callbacks_changed);
    let blocked = result
        .blockers
        .iter()
        .any(|blocker| blocker.code != Code::NoAdminCanSignIn);
    let stopped = result
        .blockers
        .iter()
        .any(|blocker| blocker.code == Code::NoAdminCanSignIn)
        || (!result.warnings.is_empty() && !request.callbacks_changed);
    out.line(Event::Check(result));
    let failure = if blocked {
        Failure::Failed("The upgrade cannot start until what the check lists is fixed.".to_owned())
    } else if stopped {
        Failure::Stopped("The upgrade would stop here. Do what the check lists first.".to_owned())
    } else {
        return Ok(());
    };
    Err(UpgradeFailed {
        failure,
        code: None,
        v2_files: V2Files::Untouched,
    })
}

/// The check's findings as text.
fn print_check(out: &Progress, dirs: &DataDirs, result: &CheckResult, acknowledged: bool) {
    match result.layout {
        FoundLayout::V3 => {
            return out.say("This data directory is already on v3. Nothing to do.");
        }
        FoundLayout::Empty => {
            return out.say(format!(
                "No v2 data in {} and {}. Nothing to do.",
                dirs.config_dir.display(),
                dirs.cache_dir.display()
            ));
        }
        FoundLayout::Interrupted => {
            return out.say(
                "An earlier upgrade did not finish. The upgrade puts the v2 files back before \
                 it checks anything: run it, or go back to v2 with droppedneedle-tool upgrade \
                 --undo --yes.",
            );
        }
        FoundLayout::V2 | FoundLayout::Unknown => {}
    }
    if let Some(counts) = &result.counts {
        out.say("The upgrade would move to v3:");
        for (name, rows) in counts.iter().filter(|(_, rows)| **rows > 0) {
            out.say(format!("  {}: {rows}", name.replace('_', " ")));
        }
    }
    if result.orphans > 0 {
        out.say(format!(
            "\nIt would first remove {} follows and approvals that belong to deleted users.",
            result.orphans
        ));
    }
    if !result.blockers.is_empty() {
        out.say("\nTo fix before upgrading:");
        for blocker in &result.blockers {
            out.say(format!(
                "  {}: {}\n    {}",
                code_name(blocker.code),
                blocker.message,
                blocker.fix
            ));
        }
    }
    if !result.warnings.is_empty() {
        out.say(format!(
            "\nThese change with the upgrade. Change them, then run it with \
             {CALLBACKS_CHANGED_FLAG}:"
        ));
        for warning in &result.warnings {
            out.say(format!("  {}", warning.message));
            if let (Some(old), Some(new)) = (&warning.old_address, &warning.new_address) {
                out.say(format!(
                    "    from  {}\n    to    {}",
                    address_text(old),
                    address_text(new)
                ));
            }
        }
        out.say(
            "If your provider allows only one address, change it as you run the upgrade, not \
             before.",
        );
    }
    if result.blockers.is_empty() && (result.warnings.is_empty() || acknowledged) {
        out.say("\nReady to upgrade.");
    }
}

/// A code as the JSON lines spell it.
fn code_name(code: Code) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn address_text(address: &Address) -> String {
    match address {
        Address::Full(text) => text.clone(),
        Address::Path(path) => format!(
            "your DroppedNeedle host, such as https://music.example.com, followed by {path}"
        ),
    }
}

/// `upgrade --fresh`: v3 starts empty, with the v2 files kept in the backup
/// folders. It moves everything in the two folders, so it wants `--yes`.
fn run_fresh(dirs: &DataDirs, yes: bool, out: &mut Progress) -> Result<(), UpgradeFailed> {
    if !yes {
        return Err(UpgradeFailed::untouched(
            Failure::Failed(format!(
                "upgrade --fresh moves everything in {} and {} into their v2-backup folders and \
                 imports nothing, so v3 starts empty. Nothing was changed. Run it again with \
                 --yes to go ahead.",
                dirs.config_dir.display(),
                dirs.cache_dir.display()
            )),
            Code::ConfirmationNeeded,
        ));
    }
    let started = upgrade::start_fresh(dirs, &mut |step| out.step(step));
    let started = started.map_err(|error| UpgradeFailed {
        failure: Failure::Failed(format!("fresh start failed: {error}")),
        code: Some(error.code()),
        v2_files: out.v2_files(dirs),
    })?;
    match started {
        FreshStart::NothingToDo(layout) => nothing_to_do(out, dirs, &layout),
        FreshStart::Done => {
            let backup = backup_folders(dirs);
            out.say("Started fresh. Nothing came across from v2: v3 starts empty.");
            out.say(format!(
                "\nYour v2 files are kept in:\n  {}\n  {}",
                backup.config, backup.cache
            ));
            out.say("Remove them once you are happy with v3:  droppedneedle-tool remove-v2-backup");
            out.say(
                "Go back to v2:                           droppedneedle-tool upgrade --undo --yes",
            );
            out.say("\nStart the server now and create the first admin account.");
            out.line(Event::Result(Finished {
                outcome: Outcome::StartedFresh,
                backup: Some(backup),
                summary: None,
            }));
        }
    }
    Ok(())
}

/// `upgrade --undo`: back to v2. It deletes the v3 data, so it wants
/// `--yes`.
fn run_undo(dirs: &DataDirs, yes: bool, out: &mut Progress) -> Result<(), UpgradeFailed> {
    let (config, cache) = (dirs.config_dir.display(), dirs.cache_dir.display());
    if !yes {
        return Err(UpgradeFailed::untouched(
            Failure::Failed(format!(
                "upgrade --undo deletes everything in {config} and {cache} except the v2-backup \
                 folders, then puts the v2 files back. Nothing was changed. Run it again with \
                 --yes to go ahead."
            )),
            Code::ConfirmationNeeded,
        ));
    }
    let undone = upgrade::undo(dirs, &mut |step| out.step(step));
    undone.map_err(|error| UpgradeFailed {
        failure: Failure::Failed(format!("undo failed: {error}")),
        code: Some(error.code()),
        v2_files: out.v2_files(dirs),
    })?;
    out.say(format!(
        "Back on v2. The v2 files are in {config} and {cache} again; the v3 data is gone."
    ));
    out.say("Set the image tag back to your v2 version, then start the server.");
    out.line(Event::Result(Finished {
        outcome: Outcome::Undone,
        backup: None,
        summary: None,
    }));
    Ok(())
}

/// `remove-v2-backup`: delete the v2 files a finished upgrade kept.
fn run_remove_backup(args: &[String]) -> Result<(), String> {
    check_flags(args, &[], false)?;
    let removed = upgrade::remove_backup(&data_dirs()?).map_err(|error| error.to_string())?;
    if removed.is_empty() {
        println!("No v2 backup found. Nothing to remove.");
    }
    for dir in removed {
        println!("removed {}", dir.display());
    }
    Ok(())
}

/// `restore --backup <file> --target-dir <dir> [--allow-downgrade]`.
fn run_restore(args: &[String]) -> Result<(), String> {
    check_flags(
        args,
        &["--backup", "--target-dir", "--allow-downgrade"],
        false,
    )?;
    let backup = required_flag(args, "--backup")?;
    let target = required_flag(args, "--target-dir")?;
    let db_path = data_dirs()?.db_path;
    let db_name = db_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no usable file name", db_path.display()))?;
    let summary = droppedneedle_tool::tooling::restore::restore_backup(
        PathBuf::from(&backup).as_path(),
        PathBuf::from(&target).as_path(),
        db_name,
        has_flag(args, "--allow-downgrade"),
    )
    .map_err(|error| error.to_string())?;
    match serde_json::to_string_pretty(&summary) {
        Ok(text) => println!("{text}"),
        Err(_) => return Err("cannot render restore summary".to_owned()),
    }
    Ok(())
}

/// `recovery-code <username>`, `recovery-code -- <username>` or
/// `recovery-code --list-admins`. The code (or the usernames) is the only
/// thing on stdout; what to do with it goes to stderr. A first argument
/// that starts with a dash is a flag unless it follows `--`.
fn run_recovery_code(args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let username = match args.as_slice() {
        ["-h" | "--help"] => {
            println!("{RECOVERY_CODE_HELP}");
            return Ok(());
        }
        ["--list-admins"] => return run_list_admins(),
        ["--", username] => *username,
        [username] if !username.starts_with('-') => *username,
        [] => {
            return Err(format!(
                "recovery-code needs a username\n{RECOVERY_CODE_HELP}"
            ));
        }
        [flag] => return Err(format!("unknown flag {flag:?}\n{RECOVERY_CODE_HELP}")),
        _ => {
            return Err(format!(
                "recovery-code takes one username\n{RECOVERY_CODE_HELP}"
            ));
        }
    };
    let issued = new_runtime()?
        .block_on(recovery_code::issue(&data_dirs()?, username))
        .map_err(|error| error.to_string())?;
    println!("{}", issued.code.recovery_code);
    eprintln!(
        "Recovery code for {username}, good for {} minutes and one use. Start the server, \
         open \"Forgot password?\" on the sign-in page and enter this username, the code and \
         a new password.",
        droppedneedle_auth::users::services::RECOVERY_TTL_SECS / 60
    );
    if !issued.has_local_password {
        eprintln!(
            "{username} has no password yet. Using the code gives the account one; its other \
             sign-in methods stay as they are."
        );
    }
    Ok(())
}

/// `recovery-code --list-admins`: admin usernames, one per line.
fn run_list_admins() -> Result<(), String> {
    let names = new_runtime()?
        .block_on(recovery_code::admin_usernames(&data_dirs()?))
        .map_err(|error| error.to_string())?;
    if names.is_empty() {
        return Err(
            "No admin account has a username, so no recovery code can be made for one. An admin \
             who can still sign in sets one in Profile > Account; then run this again."
                .to_owned(),
        );
    }
    for name in names {
        println!("{name}");
    }
    Ok(())
}

/// `reset-key --yes`. Prints counts and setting names, never a value.
fn run_reset_key(args: &[String]) -> Result<(), String> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--yes"] => {}
        ["-h" | "--help"] => {
            println!("{RESET_KEY_HELP}");
            return Ok(());
        }
        _ => return Err(format!("reset-key needs --yes\n{RESET_KEY_HELP}")),
    }
    let done = new_runtime()?
        .block_on(reset_key::reset(&data_dirs()?))
        .map_err(|error| error.to_string())?;
    match &done.forgotten {
        None => println!("Finished a reset-key that had stopped before moving the new key in."),
        Some(forgotten) => {
            println!("A new data key is in place. Cleared:");
            println!("  settings values: {}", forgotten.settings.len());
            for path in &forgotten.settings {
                println!("    {path}");
            }
            println!("  app passwords revoked: {}", forgotten.app_passwords);
            println!(
                "  single sign-on token sets dropped: {}",
                forgotten.sign_in_tokens
            );
            println!(
                "  service links removed (users link them again): {}",
                forgotten.connections
            );
        }
    }
    if let Some(old) = &done.old_key {
        println!(
            "The old key is kept as {}. It still opens backups made before this reset.",
            old.display()
        );
    }
    println!(
        "Re-enter the cleared settings. Stored Jellyfin ids are kept, so Finamp and Jellify \
         keep their pins; Subsonic picture, corrections and transcode links made before stop \
         opening. If nobody can sign in, run droppedneedle-tool recovery-code."
    );
    if let Some(config) = &done.unread_config {
        eprintln!(
            "{} is still there. Settings live in the database, so it stays unread.",
            config.display()
        );
    }
    Ok(())
}

/// `content-security-policy enforce|report-only|off`. The saved mode is the
/// only thing on stdout.
fn run_content_security_policy(args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mode = match args.as_slice() {
        ["-h" | "--help"] => {
            println!("{CONTENT_SECURITY_POLICY_HELP}");
            return Ok(());
        }
        ["enforce"] => ContentSecurityPolicyMode::Enforce,
        ["report-only"] => ContentSecurityPolicyMode::ReportOnly,
        ["off"] => ContentSecurityPolicyMode::Off,
        _ => {
            return Err(format!(
                "content-security-policy takes one of enforce, report-only or off\n\
                 {CONTENT_SECURITY_POLICY_HELP}"
            ));
        }
    };
    let saved = new_runtime()?
        .block_on(host_settings::set_content_security_policy(
            &data_dirs()?,
            mode,
        ))
        .map_err(|error| error.to_string())?;
    println!(
        "{}",
        match saved {
            ContentSecurityPolicyMode::Enforce => "enforce",
            ContentSecurityPolicyMode::ReportOnly => "report-only",
            ContentSecurityPolicyMode::Off => "off",
        }
    );
    eprintln!("Saved. Start the server.");
    Ok(())
}

/// `public-address <address>...`, `public-address --show` or
/// `public-address --clear`. The saved list is the only thing on stdout.
fn run_public_address(args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let dirs = match args.as_slice() {
        ["-h" | "--help"] => {
            println!("{PUBLIC_ADDRESS_HELP}");
            return Ok(());
        }
        [] => {
            return Err(format!(
                "public-address needs an address\n{PUBLIC_ADDRESS_HELP}"
            ));
        }
        _ => data_dirs()?,
    };
    let runtime = new_runtime()?;
    let saved = match args.as_slice() {
        ["--show"] => runtime.block_on(host_settings::public_address(&dirs)),
        ["--clear"] => runtime.block_on(host_settings::set_public_address(&dirs, Vec::new())),
        addresses => {
            if let Some(flag) = addresses.iter().find(|arg| arg.starts_with('-')) {
                return Err(format!("unknown flag {flag:?}\n{PUBLIC_ADDRESS_HELP}"));
            }
            let addresses = addresses
                .iter()
                .map(|&address| address.to_owned())
                .collect();
            runtime.block_on(host_settings::set_public_address(&dirs, addresses))
        }
    }
    .map_err(|error| error.to_string())?;
    for address in &saved {
        println!("{address}");
    }
    match (args.as_slice(), saved.is_empty()) {
        (["--show"], true) => eprintln!("No public address is saved."),
        (["--show"], false) => {}
        (_, true) => eprintln!("Cleared. Start the server."),
        (_, false) => eprintln!(
            "Saved. Start the server: changes made from a page at one of these addresses are \
             now accepted."
        ),
    }
    Ok(())
}
