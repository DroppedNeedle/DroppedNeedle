//! The orphan sweep: complete-dir debris with no owner is removed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use super::{DownloadWorker, Pass, lock_leftover};
use crate::downloads::orphans::{
    ORPHAN_MIN_AGE_SECONDS, OrphanDecision, OrphanEvidence, evaluate_orphan, job_name_parts,
};
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{LeftoverCheck, OrphanOwnership, SourceHandle};
use crate::landing::confine::{self, DownloadsFolder, Place};

/// Deepest subfolder below a complete-dir root that the orphan sweep enters
/// (for category subfolders such as `<mount>/music/droppedneedle-...`).
const MAX_ORPHAN_DEPTH: usize = 3;

/// Maximum directory entries examined per complete-dir root in one sweep.
const MAX_ORPHAN_ENTRIES: usize = 4096;

/// Most finished slskd attempts one sweep is handed, so a large history is
/// worked through over several hours. How many it looks at is also bounded
/// by the source's read budget, which ends the pass after the attempt that
/// reaches it.
/// An attempt checked through is marked in its stored handle and not handed
/// again.
const LEFTOVER_BATCH: i64 = 200;

/// Pure removal gate: the folder must sit strictly under the walked
/// root and must not be a symlink.
fn orphan_remove_allowed(root: &Path, path: &Path, is_symlink: bool) -> bool {
    !is_symlink && path != root && path.starts_with(root)
}

/// The row the next leftover sweep starts after. `rows` are the rows of the
/// attempts handed to the source (in order), `looked_at` how many of them
/// it looked at, `batch_end` the last row of the batch when it was full.
/// Attempts it checked through are marked and no longer handed over; this
/// moves past the ones it only looked at, so a run of attempts it had to
/// leave out (a name another attempt holds) does not keep the rest from
/// being reached. A source that stopped early is resumed after the last
/// attempt it looked at; one that looked at all of a full batch goes on
/// after the batch; after a short batch the sweep starts over.
fn next_leftover_cursor(after: i64, rows: &[i64], looked_at: usize, batch_end: Option<i64>) -> i64 {
    if looked_at < rows.len() {
        return looked_at
            .checked_sub(1)
            .and_then(|last| rows.get(last))
            .copied()
            .unwrap_or(after);
    }
    batch_end.unwrap_or(0)
}

/// The rows of `rows` (in the order handed to the source) it answered `wanted`
/// for. An attempt it did not reach has no answer.
fn rows_answered(rows: &[i64], checks: &[LeftoverCheck], wanted: LeftoverCheck) -> Vec<i64> {
    rows.iter()
        .zip(checks)
        .filter(|(_, check)| **check == wanted)
        .map(|(row, _)| *row)
        .collect()
}

/// The rows to mark: those the source checked through. An attempt it did not
/// reach, or had to leave out, is not marked and comes up again.
fn checked_rows(rows: &[i64], checks: &[LeftoverCheck]) -> Vec<i64> {
    rows_answered(rows, checks, LeftoverCheck::Done)
}

impl DownloadWorker {
    /// Walk the complete dirs and remove proven debris. Every ambiguous
    /// answer keeps the folder.
    pub(super) async fn orphan_pass(&self, pass: &Pass) {
        for (source_tag, root) in &pass.config.orphan_roots {
            self.orphan_root(pass, source_tag, root).await;
        }
    }

    /// Hand the next finished slskd attempts (cleaned up, their landing
    /// decided, not yet checked) to their source, which removes
    /// the numbered copies they left behind when a copy with the same bytes
    /// stays. Looks at up to [`LEFTOVER_BATCH`] attempts a pass, fewer when
    /// the source stops at its read budget, and starts over after the last.
    /// An attempt the source checked through is marked in its stored handle,
    /// so its files are read once and never again; one it had to leave out
    /// is looked at again on the next round, unless it read the files and
    /// then could not clear them: that one is kept in memory and not handed
    /// over again until the server restarts, so a folder that refuses the
    /// removal is not read every hour.
    /// An unreadable journal or claiming handle stops the pass: a name some
    /// attempt may still hold is never guessed.
    pub(super) async fn leftover_pass(&self, pass: &Pass) {
        let Some(source) = pass.source_for(&SourceTag::Soulseek) else {
            return;
        };
        let after = lock_leftover(&self.leftover).cursor;
        let (batch, claimed) = match self
            .journal
            .read_slskd_leftover_snapshot(
                after,
                LEFTOVER_BATCH,
                self.journal.db().now_unix_f64() - ORPHAN_MIN_AGE_SECONDS,
            )
            .await
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "leftover sweep cannot read attempts snapshot");
                return;
            }
        };
        if batch.is_empty() {
            if after != 0 {
                lock_leftover(&self.leftover).cursor = 0;
            }
            return;
        }
        let mut claiming = Vec::with_capacity(claimed.len());
        let mut claimed_paths: Vec<PathBuf> = Vec::new();
        for (json, paths_json) in &claimed {
            match serde_json::from_str::<SourceHandle>(json) {
                Ok(handle) => claiming.push(handle),
                Err(error) => {
                    tracing::warn!(%error, "leftover sweep stopped: a stored handle does not decode");
                    return;
                }
            }
            if !paths_json.is_empty() && paths_json != "[]" {
                match serde_json::from_str::<Vec<PathBuf>>(paths_json) {
                    Ok(paths) => claimed_paths.extend(paths),
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "leftover sweep stopped: stored materialized paths do not decode"
                        );
                        return;
                    }
                }
            }
        }
        // A finished attempt whose handle does not decode names no file to
        // look at: it is left out, and said so.
        let mut rows = Vec::with_capacity(batch.len());
        let mut settled = Vec::with_capacity(batch.len());
        {
            let mut state = lock_leftover(&self.leftover);
            for (row, json) in &batch {
                if state.given_up.contains(row) {
                    continue;
                }
                match serde_json::from_str::<SourceHandle>(json) {
                    Ok(handle) => {
                        rows.push(*row);
                        settled.push(handle);
                    }
                    Err(error) => {
                        // Said once, not on every round.
                        if state.given_up.insert(*row) {
                            tracing::warn!(%error, row, "leftover sweep skips a finished attempt: its stored handle does not decode");
                        }
                    }
                }
            }
        }
        let batch_end = batch
            .last()
            .filter(|_| i64::try_from(batch.len()) == Ok(LEFTOVER_BATCH))
            .map(|(row, _)| *row);
        if settled.is_empty() {
            lock_leftover(&self.leftover).cursor = batch_end.unwrap_or(0);
            return;
        }
        let checks = source
            .sweep_leftovers(&settled, &claiming, &claimed_paths)
            .await;
        let looked_at = checks.len();
        let done = checked_rows(&rows, &checks);
        let failed = rows_answered(&rows, &checks, LeftoverCheck::Failed);
        if !done.is_empty()
            && let Err(error) = self.journal.mark_leftovers_checked(done).await
        {
            tracing::warn!(%error, "leftover sweep cannot mark the attempts it checked");
        }
        let mut state = lock_leftover(&self.leftover);
        if !failed.is_empty() {
            state.given_up.extend(failed);
        }
        state.cursor = next_leftover_cursor(after, &rows, looked_at, batch_end);
    }

    /// Reconcile one complete dir, descending into non-DN category subfolders
    /// up to [`MAX_ORPHAN_DEPTH`] without following links or entering matched
    /// job folders.
    async fn orphan_root(&self, pass: &Pass, source_tag: &SourceTag, root: &Path) {
        let mut pending: VecDeque<(PathBuf, usize)> = VecDeque::from([(root.to_path_buf(), 0)]);
        let mut visited: usize = 0;

        while let Some((dir, depth)) = pending.pop_front() {
            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(entries) => entries,
                Err(error) => {
                    tracing::warn!(dir = %dir.display(), %error, "orphan sweep cannot read folder");
                    continue;
                }
            };
            loop {
                if visited >= MAX_ORPHAN_ENTRIES {
                    tracing::debug!(
                        root = %root.display(),
                        limit = MAX_ORPHAN_ENTRIES,
                        "orphan sweep entry limit reached"
                    );
                    return;
                }
                let entry = match entries.next_entry().await {
                    Ok(Some(entry)) => entry,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(dir = %dir.display(), %error, "orphan sweep entry failed");
                        continue;
                    }
                };
                visited += 1;
                let Ok(kind) = entry.file_type().await else {
                    continue;
                };
                if kind.is_symlink() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();
                if let Some((task_id, job_name)) = job_name_parts(&name) {
                    if !kind.is_dir() {
                        continue;
                    }
                    let evidence = self
                        .orphan_evidence(pass, source_tag, &task_id, &job_name, &path)
                        .await;
                    match evaluate_orphan(&name, false, evidence) {
                        OrphanDecision::Remove => {
                            self.remove_orphan(pass, source_tag, &task_id, &job_name, root, &path)
                                .await;
                        }
                        OrphanDecision::Keep | OrphanDecision::Ignore => {}
                    }
                } else if kind.is_dir() && depth < MAX_ORPHAN_DEPTH {
                    pending.push_back((path, depth + 1));
                }
            }
        }
    }

    /// Gather ownership evidence for one candidate folder. `None` fails
    /// closed (the folder stays).
    async fn orphan_evidence(
        &self,
        pass: &Pass,
        source_tag: &SourceTag,
        task_id: &str,
        job_name: &str,
        path: &Path,
    ) -> Option<OrphanEvidence> {
        let has_cleanup_debt = self
            .ownership
            .has_cleanup_debt(&source_tag.to_string(), task_id, job_name)
            .await
            .ok()?;
        let task_status = self.ownership.task_status(task_id).await.ok()?;
        let task_active = task_status.is_some_and(|status| {
            matches!(status.as_str(), "queued" | "downloading" | "processing")
        });
        let bundles_settled = self.ownership.bundles_settled(task_id).await.ok()?;
        let source = pass.source_for(source_tag)?;
        let handle = SourceHandle {
            job_name: job_name.to_owned(),
            ..SourceHandle::new(source_tag.clone())
        };
        // A source that cannot tell whether it still owns the job (slskd:
        // the folder name carries no peer or filenames) answers `None`,
        // and the folder stays.
        let client_job_active = source.job_active(&handle).await?;
        // Real client-side mount truth; a lookup error fails closed.
        let mount_healthy = source.mount_healthy(&handle).await?;
        let now_ms = u64::try_from(self.journal.db().clock().now_ms()).unwrap_or(0);
        let now = UNIX_EPOCH + Duration::from_millis(now_ms);
        let age_seconds = tokio::fs::symlink_metadata(path)
            .await
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .map(|age| age.as_secs_f64())
            .unwrap_or(0.0);
        Some(OrphanEvidence {
            has_cleanup_debt,
            task_active,
            bundles_settled,
            mount_healthy,
            client_job_active,
            age_seconds,
        })
    }

    /// Discard client records, then remove the folder. A discard failure
    /// keeps the folder for the next sweep. Confinement is re-asserted
    /// immediately before removal through [`confine::remove_tree_beneath`]:
    /// every component below the resolved root is opened with `O_NOFOLLOW`.
    async fn remove_orphan(
        &self,
        pass: &Pass,
        source_tag: &SourceTag,
        task_id: &str,
        job_name: &str,
        root: &Path,
        path: &Path,
    ) {
        let is_symlink = tokio::fs::symlink_metadata(path)
            .await
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(true);
        if !orphan_remove_allowed(root, path, is_symlink) {
            tracing::warn!(task_id, path = %path.display(), "orphan remove refused");
            return;
        }
        let Some(source) = pass.source_for(source_tag) else {
            return;
        };
        let handle = SourceHandle {
            job_name: job_name.to_owned(),
            ..SourceHandle::new(source_tag.clone())
        };
        if let Err(error) = source.discard(&handle).await {
            tracing::warn!(task_id, %error, "orphan client discard failed; folder kept");
            return;
        }
        let root_owned = root.to_path_buf();
        let path_owned = path.to_path_buf();
        let removed = tokio::task::spawn_blocking(move || {
            let folder = DownloadsFolder::new(root_owned);
            let real_root = folder.resolve().map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "orphan root could not be resolved",
                )
            })?;
            let placed = match confine::place(&path_owned, &[folder]) {
                Place::Inside(resolved) => resolved,
                Place::Outside => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "orphan path is outside its root or through a link",
                    ));
                }
                Place::Unknown => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "orphan root could not be resolved",
                    ));
                }
            };
            confine::remove_tree_beneath(&[real_root], &placed)
        })
        .await;
        match removed {
            Ok(Ok(())) => {
                tracing::info!(task_id, path = %path.display(), "orphan folder removed");
            }
            Ok(Err(error)) => {
                tracing::warn!(task_id, path = %path.display(), %error, "orphan folder remove failed");
            }
            Err(error) => {
                tracing::warn!(task_id, path = %path.display(), %error, "orphan folder remove task failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_attempts_checked_through_are_marked() {
        use LeftoverCheck::{Done, Failed, Skipped};
        let rows = [11, 12, 15, 20];
        // One left out, and the last two not reached (the read budget ended
        // the pass first): only the first and third rows are looked at.
        assert_eq!(checked_rows(&rows, &[Done, Skipped, Done]), [11, 15]);
        // One that failed is not marked either; it is the one set aside.
        assert_eq!(checked_rows(&rows, &[Done, Failed, Done]), [11, 15]);
        assert_eq!(
            rows_answered(&rows, &[Done, Failed, Skipped, Failed], Failed),
            [12, 20]
        );
        assert_eq!(checked_rows(&rows, &[Skipped]), Vec::<i64>::new());
        assert_eq!(checked_rows(&rows, &[Done]), [11]);
        assert_eq!(checked_rows(&rows, &[]), Vec::<i64>::new());
    }

    #[test]
    fn the_leftover_sweep_resumes_after_the_last_attempt_it_finished() {
        let rows = [11, 12, 15, 20];
        // Stopped at the budget: on after the last attempt looked at, or
        // from where it started when it looked at none.
        assert_eq!(next_leftover_cursor(10, &rows, 2, None), 12);
        assert_eq!(next_leftover_cursor(10, &rows, 3, Some(20)), 15);
        assert_eq!(next_leftover_cursor(10, &rows, 0, Some(20)), 10);
        // All looked at: after a full batch, else from the start.
        assert_eq!(next_leftover_cursor(10, &rows, 4, Some(20)), 20);
        assert_eq!(next_leftover_cursor(10, &rows, 4, None), 0);
        assert_eq!(next_leftover_cursor(10, &[], 0, None), 0);
    }

    #[test]
    fn orphan_removal_stays_confined() {
        let root = Path::new("/data/complete");
        assert!(orphan_remove_allowed(
            root,
            &root.join("droppedneedle-job"),
            false
        ));
        assert!(!orphan_remove_allowed(root, root, false));
        assert!(!orphan_remove_allowed(
            root,
            Path::new("/data/other/job"),
            false
        ));
        assert!(!orphan_remove_allowed(
            root,
            &root.join("droppedneedle-job"),
            true
        ));
    }
}
