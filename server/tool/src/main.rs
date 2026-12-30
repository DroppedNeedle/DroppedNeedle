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

mod commands;

use std::path::PathBuf;

use droppedneedle_kernel::config::AppConfig;
use droppedneedle_kernel::data_dirs::DataDirs;
use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_tool::export::callbacks::CALLBACKS_CHANGED_FLAG;

/// Usage text, printed for `help` and on bad invocations.
pub(crate) const USAGE: &str = "\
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
pub(crate) enum Failure {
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
    pub(crate) fn message(&self) -> &str {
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
        "upgrade" => commands::upgrade::run_upgrade(&args[1..]),
        "remove-v2-backup" => {
            commands::upgrade::run_remove_backup(&args[1..]).map_err(Failure::from)
        }
        "export" => commands::transfer::run_export(&args[1..]),
        "validate" => commands::transfer::run_validate(&args[1..]).map_err(Failure::from),
        "import" => commands::transfer::run_import_cmd(&args[1..], false).map_err(Failure::from),
        "dry-run" => commands::transfer::run_import_cmd(&args[1..], true).map_err(Failure::from),
        "restore" => commands::ops::run_restore(&args[1..]).map_err(Failure::from),
        "recovery-code" => commands::ops::run_recovery_code(&args[1..]).map_err(Failure::from),
        "reset-key" => commands::ops::run_reset_key(&args[1..]).map_err(Failure::from),
        "public-address" => commands::ops::run_public_address(&args[1..]).map_err(Failure::from),
        "content-security-policy" => {
            commands::ops::run_content_security_policy(&args[1..]).map_err(Failure::from)
        }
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
pub(crate) fn flag_value(args: &[String], flag: &str) -> Result<Option<String>, String> {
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
pub(crate) fn required_flag(args: &[String], flag: &str) -> Result<String, String> {
    match flag_value(args, flag)? {
        Some(value) => Ok(value),
        None => Err(format!("missing required {flag}\n{USAGE}")),
    }
}

/// True when the bare `flag` is present.
pub(crate) fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| arg == flag)
}

/// Reject anything that is not a known flag or its value. `positional`
/// allows one trailing non-flag argument (the validate file).
pub(crate) fn check_flags(args: &[String], known: &[&str], positional: bool) -> Result<(), String> {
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
pub(crate) fn read_passphrase(args: &[String]) -> Result<Secret, String> {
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

/// The folder holding `path`; `.` for a bare file name.
pub(crate) fn folder_of(path: &std::path::Path) -> PathBuf {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), std::path::Path::to_path_buf)
}

/// The single-threaded runtime the import pipeline runs on.
pub(crate) fn new_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start runtime: {error}"))
}

/// The config and cache folders the server would use, from the same
/// environment.
pub(crate) fn data_dirs() -> Result<DataDirs, String> {
    AppConfig::load()
        .map(|config| DataDirs::from_config(&config))
        .map_err(|error| error.to_string())
}
