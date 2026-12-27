//! Read-only upgrade preflight checks, disk-space estimates, scratch export
//! validation, and blocker/warning reporting.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::Value;

use super::{
    CARRIED_FILE_DIRS, DANGLING_USER_REF, DISK_HEADROOM_BYTES, EXPORT_FILE_NAME, Exported, MIB,
    UpgradeError, UpgradeRequest, bundle_refusal, check_dir, export_validated, failed,
    fresh_passphrase, issue_list, too_old_fix, unknown_layout,
};
use crate::export::callbacks::{self, AddressChange, CallbackCheck, check_callbacks};
use crate::export::exporter::V2Snapshot;
use crate::export::scratch::{ScratchFolder, UNLOCKED_PREFIX, remove_unless_owned};
use crate::export::v2dir::{self, V2Dirs};
use crate::export::{ExportError, ExportRequest};
use crate::import::ValidationIssue;
use droppedneedle_kernel::data_dirs::{DataDirs, Layout, detect};
use droppedneedle_kernel::db::backup::{WalState, wal_path, wal_state};
use droppedneedle_kernel::db::error::DbError;
use droppedneedle_kernel::db::{reject_remote_filesystem, reject_symlink};
use droppedneedle_kernel::upgrade_progress::{
    Address, Blocker, CallbackFeature, CheckResult, Code, FoundLayout, Warning,
};

/// Everything that refuses the run before anything moves: first
/// [`place_refusals`], then [`data_refusals`].
pub(super) fn refusals(dirs: &DataDirs, export_inputs: bool) -> Vec<UpgradeError> {
    let mut found = place_refusals(dirs);
    found.extend(data_refusals(dirs, export_inputs));
    found
}

/// What makes the cache folder no place for the upgrade's files: paths
/// the in-place upgrade does not handle, a database the server would not
/// open there, too little free disk.
fn place_refusals(dirs: &DataDirs) -> Vec<UpgradeError> {
    let mut found = Vec::new();
    if dirs.db_path.parent() != Some(dirs.cache_dir.as_path()) {
        found.push(UpgradeError::UnsupportedPaths {
            reason: "the database is not directly inside the cache folder",
        });
    }
    if let (Ok(config), Ok(cache)) = (
        std::fs::canonicalize(&dirs.config_dir),
        std::fs::canonicalize(&dirs.cache_dir),
    ) && (config.starts_with(&cache) || cache.starts_with(&config))
    {
        found.push(UpgradeError::UnsupportedPaths {
            reason: "the config and cache folders are inside one another",
        });
    }
    // The import opens the new database where v2's was, as the server
    // does, and both refuse a path through a link or a filesystem SQLite
    // cannot lock safely. Found only then, the run would already have
    // moved the v2 files, and a fresh start would leave a server that
    // cannot start. A database file that is a link never gets here: the
    // layout reads it as unknown, and `unknown_layout` says what to do.
    for refused in [
        reject_symlink(&dirs.db_path),
        reject_remote_filesystem(&dirs.db_path),
    ] {
        match refused {
            Ok(()) => {}
            Err(DbError::Io(error)) => {
                found.push(failed("read the filesystem of", &dirs.cache_dir, error));
            }
            Err(error) => found.push(UpgradeError::DatabasePlace(error)),
        }
    }
    if let Err(error) = check_free_disk(dirs) {
        found.push(error);
    }
    found
}

/// What in the v2 files refuses the run. `export_inputs` adds the two
/// files every export needs; a fresh start exports nothing.
fn data_refusals(dirs: &DataDirs, export_inputs: bool) -> Vec<UpgradeError> {
    let mut found = Vec::new();
    for backup in [dirs.config_backup(), dirs.cache_backup()] {
        if std::fs::symlink_metadata(&backup).is_ok() {
            found.push(UpgradeError::BackupExists(backup));
        }
    }
    // The writes in the -wal file are read from a copy of it, which needs
    // the file to be readable.
    if let WalState::Unreadable(error) = wal_state(&dirs.db_path) {
        found.push(UpgradeError::WalUnreadable {
            path: wal_path(&dirs.db_path),
            reason: error.to_string(),
        });
    }
    // The two files every export needs. Checked here so a missing one is
    // reported at its real path, with nothing moved.
    if export_inputs {
        if let Err(error) = v2dir::read_data_enc_key(&dirs.config_dir) {
            found.push(error.into());
        }
        if let Err(error) = v2dir::read_config(&dirs.config_dir) {
            found.push(error.into());
        }
    }
    found
}

/// The export bundle and the new database both land in the cache folder
/// while the v2 files are still there. Each is at most the size of the v2
/// database plus the files the bundle carries. A v2 that left writes in its
/// `-wal` file also needs room for the copy they are read from. The check
/// writes less than that there: the copy and one export.
fn check_free_disk(dirs: &DataDirs) -> Result<(), UpgradeError> {
    let dir = dirs.cache_dir.as_path();
    let database = std::fs::metadata(&dirs.db_path).map_or(0, |meta| meta.len());
    let carried: u64 = CARRIED_FILE_DIRS
        .iter()
        .map(|carried| dir_bytes(&dir.join(carried)))
        .sum();
    let needed = database
        .saturating_add(carried)
        .saturating_mul(2)
        .saturating_add(copy_bytes(dirs))
        .saturating_add(DISK_HEADROOM_BYTES);
    let free = droppedneedle_library::adapters::free_bytes_for(dir)
        .map_err(|error| failed("measure free space in", dir, error))?;
    if free >= needed {
        return Ok(());
    }
    Err(UpgradeError::NotEnoughDisk {
        dir: dir.to_owned(),
        needed_mib: needed.div_ceil(MIB),
        free_mib: free / MIB,
    })
}

/// The size of the copy a v2 database that left writes in its `-wal` file
/// is read from ([`V2Snapshot`]); 0 when it is read where it is.
fn copy_bytes(dirs: &DataDirs) -> u64 {
    match wal_state(&dirs.db_path) {
        WalState::HoldsData(wal) => std::fs::metadata(&dirs.db_path)
            .map_or(0, |meta| meta.len())
            .saturating_add(wal),
        WalState::Absent | WalState::Empty | WalState::Unreadable(_) => 0,
    }
}

/// Bytes held by the regular files under `dir`. Links are not followed and
/// an unreadable entry counts as nothing: this only feeds an estimate.
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(dir_bytes(&entry.path()));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Said of a blocker the operator cannot put right in the v2 data.
const REPORT_IT: &str = "If the check finds it again, report it with this message.";

/// Said of a file or folder the upgrade could not read or write.
const OWNER_FIX: &str =
    "Check that the user in PUID and PGID owns the config and cache folders, then check again.";

/// The start of the name of each scratch folder a check or the run's
/// callback read makes in the cache folder's `.upgrade-check`.
pub const CHECK_SCRATCH_PREFIX: &str = "droppedneedle-upgrade-check-";

/// What the upgrade would find, leaving the v2 files as they are: the
/// layout, every check it runs before it moves anything, the callback
/// addresses that change, and an export of the v2 data with its validation
/// and the import's check of its bundle, which also counts what would move.
/// The export, and the copy of a v2 database that left writes in its
/// `-wal` file, are written to private folders in the cache folder's
/// `.upgrade-check` and removed again; they wait until the cache folder
/// could take the upgrade, which writes more there. An interrupted layout
/// is reported as it is: the upgrade rolls it back before it checks
/// anything, and so can the check only after that.
pub fn check(request: &UpgradeRequest) -> CheckResult {
    let dirs = &request.dirs;
    let mut result = CheckResult {
        layout: FoundLayout::V2,
        counts: None,
        orphans: 0,
        blockers: Vec::new(),
        warnings: Vec::new(),
    };
    match detect(dirs) {
        Layout::V2 => {}
        Layout::Interrupted => result.layout = FoundLayout::Interrupted,
        Layout::V3 => result.layout = FoundLayout::V3,
        Layout::Empty => result.layout = FoundLayout::Empty,
        Layout::Unknown(reason) => {
            result.layout = FoundLayout::Unknown;
            add_blocker(&mut result.blockers, &unknown_layout(reason));
        }
    }
    if result.layout != FoundLayout::V2 {
        return result;
    }
    let place = place_refusals(dirs);
    let fits = place.is_empty();
    let data = data_refusals(dirs, true);
    for refusal in place.iter().chain(&data) {
        add_blocker(&mut result.blockers, refusal);
    }
    if !fits {
        return result;
    }
    let exportable = result.blockers.is_empty();
    let scratch = match open_check_dir(dirs) {
        Ok(scratch) => scratch,
        Err(error) => {
            add_blocker(&mut result.blockers, &error);
            return result;
        }
    };
    look(request, scratch.path(), exportable, &mut result);
    close_check_dir(dirs, scratch);
    result
}

/// Read the callback addresses, then, when `exportable`, export and
/// validate, writing every scratch file in `scratch`. Each is removed
/// before this returns.
fn look(request: &UpgradeRequest, scratch: &Path, mut exportable: bool, result: &mut CheckResult) {
    let dirs = &request.dirs;
    // One copy of a v2 database that left writes in its -wal file serves
    // the callback read and the export.
    let v2_db = match V2Snapshot::take(&dirs.db_path, scratch) {
        Ok(v2_db) => v2_db,
        Err(error) => {
            add_blocker(&mut result.blockers, &error.into());
            return;
        }
    };
    match check_callbacks(&dirs.config_dir, v2_db.path(), &request.base_path, scratch) {
        Ok(callbacks) => {
            result.warnings = warnings(&callbacks);
            if let Some(names) = callbacks.unreachable_admins() {
                result.blockers.push(admin_blocker(names));
            }
        }
        Err(error) => {
            exportable = false;
            add_blocker(&mut result.blockers, &error.into());
        }
    }
    if exportable {
        check_export(request, v2_db.path(), scratch, result);
    }
}

/// Export the v2 data, reading the database at `v2_db`, validate it as
/// the upgrade does, check its bundle as the import does, and count what
/// it carries. Anything that stops the export is a blocker, as are
/// validation errors other than the orphan rows the upgrade removes by
/// itself, and anything the bundle check refuses.
fn check_export(request: &UpgradeRequest, v2_db: &Path, scratch: &Path, result: &mut CheckResult) {
    let (exported, bundle) = match scratch_export(request, v2_db, scratch) {
        Ok(checked) => checked,
        Err(error) => {
            add_blocker(&mut result.blockers, &error);
            return;
        }
    };
    let mut orphans = HashSet::new();
    let mut invalid = Vec::new();
    for issue in exported.errors {
        match repaired_record(&issue) {
            Some(record) => {
                orphans.insert(record);
            }
            None => invalid.push(issue),
        }
    }
    if !invalid.is_empty() {
        add_blocker(&mut result.blockers, &UpgradeError::Invalid(invalid));
    }
    if let Some(refused) = bundle {
        add_blocker(&mut result.blockers, &refused);
    }
    result.counts = Some(export_counts(&exported.root, &orphans));
    result.orphans = count(orphans.len());
}

/// The record a validation error names when the upgrade's orphan repair
/// removes it: a follow or approval of a user the export does not hold.
fn repaired_record(issue: &ValidationIssue) -> Option<String> {
    let record = issue.path.split('.').next().unwrap_or_default();
    let repaired = record.starts_with("follows[") || record.starts_with("approvals[");
    (issue.code == DANGLING_USER_REF && repaired).then(|| record.to_owned())
}

/// Export into a private scratch folder of its own in `scratch` and
/// validate the result, then remove the folder. Once nothing but orphan
/// rows stands in the way, the bundle gets the check the import gives it
/// before it writes anything; what that refuses comes back beside the
/// export.
fn scratch_export(
    request: &UpgradeRequest,
    v2_db: &Path,
    scratch: &Path,
) -> Result<(Exported, Option<UpgradeError>), UpgradeError> {
    let dirs = &request.dirs;
    let passphrase = fresh_passphrase()?;
    let folder = ScratchFolder::create(scratch, CHECK_SCRATCH_PREFIX)
        .map_err(|error| failed("create", scratch, error))?;
    let export = ExportRequest {
        v2: V2Dirs {
            config_dir: dirs.config_dir.clone(),
            cache_dir: dirs.cache_dir.clone(),
            plugins_dir: dirs.plugins_dir.clone(),
        },
        db_path: Some(v2_db.to_owned()),
        passphrase,
        exported_at: None,
        v2_commit: request.v2_commit.clone(),
    };
    let exported = export_validated(&export, &folder.path().join(EXPORT_FILE_NAME));
    let importable = |exported: &Exported| {
        let mut errors = exported.errors.iter();
        errors.all(|issue| repaired_record(issue).is_some())
    };
    let bundle = match &exported {
        Ok(exported) if importable(exported) => bundle_refusal(&exported.root, folder.path()),
        _ => None,
    };
    let shown = folder.path().to_owned();
    let removed = folder.remove();
    let exported = exported?;
    removed.map_err(|error| failed("delete", &shown, error))?;
    Ok((exported, bundle))
}

/// A scratch folder of this check's own inside the cache folder's check
/// folder, after removing what killed checks left there. The check folder
/// is made owner-only when it is not there.
pub(super) fn open_check_dir(dirs: &DataDirs) -> Result<ScratchFolder, UpgradeError> {
    let dir = check_dir(dirs);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => remove_stale_scratch(&dir),
        Ok(_) => return Err(UpgradeError::NotAFolder(dir)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(failed("read", &dir, error)),
    }
    // A check ending beside this one removes the check folder once it is
    // empty, and its sweep removes a folder still being made, so either can
    // vanish under this one: then it is made once more.
    let mut tries = 2;
    loop {
        tries -= 1;
        let made = ensure_private_dir(&dir)
            .and_then(|()| ScratchFolder::create(&dir, CHECK_SCRATCH_PREFIX));
        match made {
            Ok(owned) => return Ok(owned),
            Err(error) if tries > 0 && error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed("create", &dir, error)),
        }
    }
}

/// An owner-only folder at `dir`, unless one is there already.
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

/// Remove this check's scratch folder, then the check folder once it is
/// empty. A check running beside this one keeps its own folder there, and
/// removes the check folder after it.
pub(super) fn close_check_dir(dirs: &DataDirs, owned: ScratchFolder) {
    let shown = owned.path().display().to_string();
    if let Err(error) = owned.remove() {
        tracing::warn!(%error, dir = %shown, "cannot remove the upgrade check's scratch folder");
    }
    let dir = check_dir(dirs);
    match std::fs::remove_dir(&dir) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) => {}
        Err(error) => {
            tracing::warn!(%error, dir = %dir.display(), "cannot remove the upgrade check's folder");
        }
    }
}

/// Remove the scratch folders of checks and runs that were killed before
/// they could, half-made ones included: they hold password hashes and
/// listening history. Those of live checks and runs are left alone.
fn remove_stale_scratch(scratch: &Path) {
    let Ok(entries) = std::fs::read_dir(scratch) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let stale = name.starts_with(CHECK_SCRATCH_PREFIX) || name.starts_with(UNLOCKED_PREFIX);
        if stale && let Err(error) = remove_unless_owned(&entry.path()) {
            tracing::warn!(%error, "cannot remove an earlier upgrade check's scratch folder");
        }
    }
}

/// What an export holds, by the names the import report counts under.
/// `orphans` are the follows and approvals the upgrade removes first.
fn export_counts(root: &Value, orphans: &HashSet<String>) -> BTreeMap<String, u64> {
    let list = |name: &str| root.get(name).and_then(Value::as_array);
    let length = |name: &str| list(name).map_or(0, |records| count(records.len()));
    let removed = |name: &str| {
        let prefix = format!("{name}[");
        count(
            orphans
                .iter()
                .filter(|record| record.starts_with(&prefix))
                .count(),
        )
    };
    let per_user = |field: &str| {
        list("users").map_or(0, |users| {
            users
                .iter()
                .filter_map(|user| user.get(field).and_then(Value::as_array))
                .map(|records| count(records.len()))
                .sum()
        })
    };
    let mut counts = BTreeMap::from([
        ("user".to_owned(), length("users")),
        ("provider".to_owned(), per_user("providers")),
        ("app_password".to_owned(), per_user("app_passwords")),
        (
            "follow".to_owned(),
            length("follows").saturating_sub(removed("follows")),
        ),
        (
            "approval".to_owned(),
            length("approvals").saturating_sub(removed("approvals")),
        ),
        ("event_city".to_owned(), length("event_cities")),
        ("event_seen".to_owned(), length("event_seen")),
        ("connection".to_owned(), length("user_connections")),
    ]);
    let sections = list("attachments")
        .into_iter()
        .flatten()
        .filter_map(|attachment| attachment.get("sections").and_then(Value::as_object))
        .flatten();
    for (name, rows) in sections {
        *counts.entry(name.clone()).or_default() += rows.as_u64().unwrap_or(0);
    }
    counts
}

fn count(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

/// Add the blocker `error` reports, unless the same one is listed: a
/// `-wal` file or an unreadable config refuses both the checks and the
/// callback read in the same words.
fn add_blocker(blockers: &mut Vec<Blocker>, error: &UpgradeError) {
    let found = blocker(error);
    if !blockers.contains(&found) {
        blockers.push(found);
    }
}

/// What is wrong and what to do about it, for one refusal.
fn blocker(error: &UpgradeError) -> Blocker {
    if let UpgradeError::V2TooOld(reason) = error {
        return Blocker {
            code: error.code(),
            message: format!("This v2 is too old to upgrade from: {reason}."),
            fix: too_old_fix("check again."),
        };
    }
    let key_fix = "Put back the key file v2 ran with, which holds DATA_ENC_KEY.";
    let (message, fix) = match error {
        UpgradeError::UnknownLayout(reason) => (
            format!("Cannot tell what this data directory holds: {reason}."),
            "Compare the config and cache folders with docs/upgrading-from-v2.md.",
        ),
        UpgradeError::UnsupportedPaths { reason } => (
            format!("The in-place upgrade does not handle this layout: {reason}."),
            "Use the export and import commands instead.",
        ),
        UpgradeError::DatabasePlace(DbError::SymlinkRefused { path }) => (
            format!(
                "{} is a link, and v3 never opens its database through one.",
                path.display()
            ),
            "Use the real folder as the cache folder, not a link to it.",
        ),
        UpgradeError::DatabasePlace(error @ DbError::NonLocalFilesystem { .. }) => (
            sentence(error),
            "Do that with the container stopped, then check again.",
        ),
        UpgradeError::LinkedDatabaseFile { path, target } => (
            format!(
                "{} is a link to {}, and v3 never opens its database through one.",
                path.display(),
                target.display()
            ),
            "With v2 stopped, move the file it points at, with its -wal file if there is one, \
             into the cache folder in place of the link, then check again.",
        ),
        UpgradeError::NotAFolder(_) => (sentence(error), "Move it away, then check again."),
        UpgradeError::Io { .. } | UpgradeError::DatabasePlace(_) => (sentence(error), OWNER_FIX),
        UpgradeError::BackupExists(path) => (
            format!("{} already exists.", path.display()),
            "Move it away or delete it.",
        ),
        UpgradeError::WalUnreadable { path, reason }
        | UpgradeError::Export(ExportError::V2WalUnreadable { path, reason }) => (
            format!("Cannot read {}: {reason}.", path.display()),
            "Make it readable by the user the upgrade runs as.",
        ),
        UpgradeError::NotEnoughDisk {
            dir,
            needed_mib,
            free_mib,
        } => (
            format!(
                "The upgrade needs about {needed_mib} MiB free in {} and only {free_mib} MiB \
                 is free.",
                dir.display()
            ),
            "Free some space there.",
        ),
        UpgradeError::Export(ExportError::V2KeyNotFound { path }) => (
            format!("v2's key file {} is missing.", path.display()),
            key_fix,
        ),
        UpgradeError::Export(ExportError::V2KeyInvalid) => (
            "v2's key file holds no usable DATA_ENC_KEY.".to_owned(),
            key_fix,
        ),
        UpgradeError::Export(ExportError::V2KeyMismatch { .. }) => (
            "v2's stored passwords and API keys do not open with the DATA_ENC_KEY in its key \
             file."
                .to_owned(),
            key_fix,
        ),
        UpgradeError::Export(
            error @ (ExportError::V2ConfigUnreadable { .. }
            | ExportError::V2ConfigInvalid
            | ExportError::InstanceIdMissing),
        ) => (sentence(error), "Put back the config.json v2 ran with."),
        UpgradeError::Export(error @ ExportError::V2Database { .. }) => (
            sentence(error),
            "Check that the cache folder holds the library.db v2 ran on, and that it can be \
             read.",
        ),
        UpgradeError::Invalid(issues) => (
            format!(
                "The export from v2 did not pass validation: {}.",
                issue_list(issues)
            ),
            REPORT_IT,
        ),
        other => (sentence(other), REPORT_IT),
    };
    Blocker {
        code: error.code(),
        message,
        fix: fix.to_owned(),
    }
}

/// An error's text as a sentence: a capital first and a full stop last.
fn sentence(error: &dyn std::fmt::Display) -> String {
    let text = error.to_string();
    let mut chars = text.chars();
    let mut sentence: String = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

/// The stop no acknowledgement lifts: single sign-on is on and no admin
/// could get back in without it.
fn admin_blocker(names: &[String]) -> Blocker {
    let one = names.len() == 1;
    Blocker {
        code: Code::NoAdminCanSignIn,
        message: format!(
            "No admin could get back in if single sign-on failed: {} {} no password and no \
             username.",
            names.join(", "),
            if one { "has" } else { "have" },
        ),
        fix: format!(
            "Set a username for {} in v2 (Profile).",
            if one { "it" } else { "one of them" }
        ),
    }
}

/// The addresses that change, one warning each, then the open MusicBrainz
/// edits.
fn warnings(check: &CallbackCheck) -> Vec<Warning> {
    let mut found: Vec<Warning> = check
        .changes
        .iter()
        .map(|change| Warning {
            feature: feature(change.feature),
            message: change_message(check, change),
            old_address: Some(address(&change.old)),
            new_address: Some(address(&change.new)),
        })
        .collect();
    let edits = check.open_contributions;
    if edits > 0 {
        let (noun, them) = if edits == 1 {
            ("edit", "it")
        } else {
            ("edits", "them")
        };
        found.push(Warning {
            feature: CallbackFeature::MusicbrainzContributions,
            message: format!(
                "{edits} {noun} open in MusicBrainz's release editor will not come back. Finish \
                 {them} in v2 first, or start {them} again from v3."
            ),
            old_address: None,
            new_address: None,
        });
    }
    found
}

fn feature(feature: callbacks::CallbackFeature) -> CallbackFeature {
    match feature {
        callbacks::CallbackFeature::SingleSignOn => CallbackFeature::SingleSignOn,
        callbacks::CallbackFeature::Spotify => CallbackFeature::Spotify,
        callbacks::CallbackFeature::MusicbrainzContributions => {
            CallbackFeature::MusicbrainzContributions
        }
    }
}

fn address(address: &callbacks::Address) -> Address {
    match address {
        callbacks::Address::Full(text) => Address::Full(text.clone()),
        callbacks::Address::Path(path) => Address::Path(path.clone()),
    }
}

/// Where to change one address, and for single sign-on how an admin gets
/// back in if it fails after the upgrade.
fn change_message(check: &CallbackCheck, change: &AddressChange) -> String {
    let mut lines = vec![
        match change.feature {
            callbacks::CallbackFeature::SingleSignOn => {
                "Change the redirect address at your single sign-on provider."
            }
            callbacks::CallbackFeature::Spotify => {
                "Change the redirect URI in the Spotify developer dashboard."
            }
            callbacks::CallbackFeature::MusicbrainzContributions => "",
        }
        .to_owned(),
    ];
    if change.feature == callbacks::CallbackFeature::SingleSignOn {
        if matches!(change.new, callbacks::Address::Path(_)) {
            lines.push(
                "The upgrade keeps v2's address in v3's settings: enter the new one under \
                 Settings > Sign-in and access too."
                    .to_owned(),
            );
        }
        if let Some(admins) = check
            .admins
            .as_ref()
            .filter(|_| check.unreachable_admins().is_none())
        {
            if let (false, Some(username)) = (admins.any_password, admins.usernames.first()) {
                lines.push(format!(
                    "No admin has a password. If single sign-on fails after the upgrade, stop \
                     the server and run droppedneedle-tool recovery-code {username}."
                ));
            }
            for name in &admins.unnamed {
                lines.push(format!(
                    "Admin {name} has no username, so recovery-code cannot reach it. Set one \
                     in v2 (Profile)."
                ));
            }
        }
    }
    lines.join(" ")
}
