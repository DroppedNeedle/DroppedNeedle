//! CLI handlers for sealed v2 export, export validation, and offline import
//! / dry-run commands.

use std::path::PathBuf;

use droppedneedle_kernel::config::AppConfig;
use droppedneedle_kernel::data_dirs::refuse_unfinished_restore;
use droppedneedle_kernel::db::datalock::DataLock;
use droppedneedle_tool::export::callbacks::{CALLBACKS_CHANGED_FLAG, check_callbacks};
use droppedneedle_tool::export::v2dir::{V2Dirs, resolve_db_path};
use droppedneedle_tool::export::{ExportRequest, LeftBehind, export_v2_to_file};
use droppedneedle_tool::r#import::ExitCode;
use droppedneedle_tool::tooling::upgrade::{self, OfflineImport};
use serde::Deserialize as _;

use crate::{
    Failure, USAGE, check_flags, flag_value, folder_of, has_flag, new_runtime, read_passphrase,
    required_flag,
};

/// `export --v2-root <dir> --out <file> [...]`. Like the upgrade, it stops
/// while callback addresses change and `--callbacks-changed` is absent.
pub(crate) fn run_export(args: &[String]) -> Result<(), Failure> {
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
pub(crate) fn run_validate(args: &[String]) -> Result<(), String> {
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
pub(crate) fn run_import_cmd(args: &[String], dry_run: bool) -> Result<(), String> {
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
