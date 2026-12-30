//! CLI handlers for `upgrade` (`--check`, `--fresh`, `--undo`) and
//! `remove-v2-backup`, including human and `--progress json` output.

use std::fmt::Display;
use std::time::{Duration, Instant};

use droppedneedle_kernel::config::AppConfig;
use droppedneedle_kernel::data_dirs::{DataDirs, Layout, detect};
use droppedneedle_kernel::upgrade_progress::{
    self as lines, Address, BackupFolders, CheckResult, Code, Event, FailedLine, Finished,
    FoundLayout, Line, Outcome, ProgressLine, StepId, StepLine, V2Files,
};
use droppedneedle_tool::export::LeftBehind;
use droppedneedle_tool::export::callbacks::CALLBACKS_CHANGED_FLAG;
use droppedneedle_tool::tooling::upgrade::{
    self, FreshStart, Step, Summary, UpgradeError, UpgradeRequest, Upgraded,
};

use crate::{Failure, USAGE, check_flags, data_dirs, flag_value, has_flag, new_runtime};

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
pub(crate) fn run_upgrade(args: &[String]) -> Result<(), Failure> {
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
pub(crate) fn run_remove_backup(args: &[String]) -> Result<(), String> {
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
