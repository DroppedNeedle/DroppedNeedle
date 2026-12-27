//! CLI handlers for offline operations: `restore`, `recovery-code`,
//! `reset-key`, `public-address`, and `content-security-policy`.

use std::path::PathBuf;

use droppedneedle_kernel::runtime_config::sections::ContentSecurityPolicyMode;
use droppedneedle_tool::tooling::{host_settings, recovery_code, reset_key};

use crate::{check_flags, data_dirs, has_flag, new_runtime, required_flag};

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

/// `restore --backup <file> --target-dir <dir> [--allow-downgrade]`.
pub(crate) fn run_restore(args: &[String]) -> Result<(), String> {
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
pub(crate) fn run_recovery_code(args: &[String]) -> Result<(), String> {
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
pub(crate) fn run_reset_key(args: &[String]) -> Result<(), String> {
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
pub(crate) fn run_content_security_policy(args: &[String]) -> Result<(), String> {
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
pub(crate) fn run_public_address(args: &[String]) -> Result<(), String> {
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
