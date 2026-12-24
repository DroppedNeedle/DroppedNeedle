//! The retry pass: settled tasks whose backoff elapsed reimport preserved
//! files when eligible or spawn successors.

use std::sync::Arc;

use super::landings::Origin;
use super::{DownloadWorker, Pass};
use crate::downloads::queue_rows::RetryStop;
use crate::downloads::recovery::plan_retry;
use crate::downloads::state::{AttemptState, TaskStatus};
use crate::downloads::store::{AttemptRow, NewTask, ReimportStart, TaskRow};
use crate::reason::Reason;

/// What one retry step did.
enum Retried {
    Spawned,
    Stopped(RetryStop),
    Nothing,
}

/// What one preserved-file auto-reimport attempt decided inside its write.
enum ReimportRetry {
    Begun {
        task: Box<TaskRow>,
        attempt: Box<AttemptRow>,
        was_partial: bool,
    },
    FilesGone,
    Stopped(RetryStop),
    Skip,
}

/// Whether a settled task's failure is a local/landing fault that should
/// retry importing its preserved files on disk before spawning a fresh
/// download. Uses an explicit allowlist so source/size/empty outcomes never
/// waste a retry reimporting bad or absent transfers.
fn should_auto_reimport(task: &TaskRow) -> bool {
    match task.outcome_code {
        Some(
            Reason::LocalFault
            | Reason::TagsUnsupported
            | Reason::LibraryChanged
            | Reason::LibraryUnavailable
            | Reason::LibraryFolderMissing
            | Reason::LibraryOff
            | Reason::NamingScriptFailed
            | Reason::ImportFailed
            | Reason::FilesUnlisted
            | Reason::OutsideDownloadsFolder
            | Reason::JournalUnreadable
            | Reason::SettingsUnreadable
            | Reason::AcoustidUnavailable
            | Reason::MusicbrainzUnavailable
            | Reason::TargetOccupied
            | Reason::UpgradeBlocked,
        ) => true,
        Some(Reason::FilesMissing) => task.retry_count == 0,
        _ => false,
    }
}

/// Whether a settled failure's source class earns further automatic
/// retries. Unavailable or unsuitable sources get exactly one: a second
/// generation re-runs the same searches against the same settings and
/// fails the same way, so after the first retry the Wanted watch is the
/// only follow-up. Transient outcomes keep the full ladder.
fn source_class_allows_retries(outcome: Option<&Reason>, retry_count: i64) -> bool {
    if retry_count < 1 {
        return true;
    }
    !matches!(
        outcome,
        Some(Reason::NoSource | Reason::NothingAllowed | Reason::WeakMatch)
    )
}

/// The retry successor row for a settled task: same ask, one generation
/// on. `None` for a task that is not settled yet.
pub(super) fn successor_row(task: &TaskRow) -> Option<NewTask> {
    let spawn = plan_retry(
        &task.id,
        task.status,
        task.origin.as_str(),
        task.retry_count,
    )?;
    // Successor ids keep the 32-hex shape the orphan parser recognises;
    // the retry generation rides in `retry_count`.
    Some(NewTask {
        id: hex_task_id(&spawn.task_id),
        user_id: task.user_id.clone(),
        artist_name: task.artist_name.clone(),
        album_title: task.album_title.clone(),
        release_group_mbid: task.release_group_mbid.clone(),
        origin: spawn.origin.as_str().to_owned(),
        retry_count: spawn.retry_count,
    })
}

/// Fold a retry successor id into the 32-hex shape: the planned
/// `{task}-r{n}` suffix breaks the orphan parser, so hash it down while
/// the generation rides in `retry_count`. FNV-1a, stable across processes
/// (the std `DefaultHasher` is process-randomised, so a successor id must
/// never depend on it).
fn hex_task_id(planned: &str) -> String {
    fn fnv1a(text: &str, seed: u64) -> u64 {
        let mut hash = seed;
        for byte in text.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }
    let first = fnv1a(planned, 0xcbf2_9ce4_8422_2325);
    let second = fnv1a(planned, 0x8422_2325_cbf2_9ce4 ^ first);
    format!("{first:016x}{second:016x}")
}

impl DownloadWorker {
    /// Retry terminal tasks whose backoff elapsed: allowlisted local/landing
    /// faults with preserved files reimport from disk first; otherwise spawn
    /// a fresh successor. The successor id is deterministic per (task,
    /// generation), and the existence check, detail copy and insert share one
    /// write, so a crash or a failed insert simply retries on the next pass.
    pub(super) async fn retry_pass(self: &Arc<Self>, pass: &Pass) {
        let now = pass.now;
        let max = i64::from(pass.config.retry.auto_retry_max());
        if max == 0 {
            return;
        }
        let retryable = match self.journal.read_retryable(max).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "retryable download read failed");
                return;
            }
        };
        for task in retryable {
            let anchor = task.completed_at.unwrap_or(task.updated_at);
            let due = pass.config.retry.next_retry_at(
                u32::try_from(task.retry_count.max(0)).unwrap_or(u32::MAX),
                anchor,
                task.status.as_str(),
            );
            if due.is_none_or(|at| at > now) {
                continue;
            }
            if should_auto_reimport(&task) {
                let Some(attempts) = self.attempts(&task.id).await else {
                    continue;
                };
                let preserved = attempts.into_iter().rev().find(|attempt| {
                    attempt.row.state == AttemptState::Preserved && attempt.handle.is_some()
                });
                if let Some(attempt) = preserved
                    && let Some(handle) = attempt.handle
                    && let Some(source) = pass.source_for(&attempt.row.source).cloned()
                {
                    if pass.library.is_some() {
                        // Wait for the library folder rather than falling
                        // through to a redundant fresh download.
                        continue;
                    }
                    // Claim the in-flight slot before moving the task to
                    // `processing` so no pass can observe a processing task
                    // without its landing.
                    let Some(slot) = self.claim(&task.id) else {
                        continue;
                    };
                    let source_task = task.clone();
                    let attempt_id = attempt.row.id.clone();
                    let reimport = self
                        .step("downloads.retry_reimport", move |store| {
                            let Some(fresh_task) = store.get_task(&source_task.id)? else {
                                return Ok(ReimportRetry::Skip);
                            };
                            if !matches!(
                                fresh_task.status,
                                TaskStatus::Failed | TaskStatus::Partial
                            ) {
                                return Ok(ReimportRetry::Skip);
                            }
                            if crate::held::store::HeldRows::new(store.conn())
                                .ask_holds(&source_task.id)?
                            {
                                return Ok(ReimportRetry::Skip);
                            }
                            let stop = match store.live_twin(&source_task.id)? {
                                Some(live) => Some(RetryStop::Downloading(live)),
                                None => store
                                    .retry_already_held(&fresh_task)?
                                    .then_some(RetryStop::InLibrary),
                            };
                            if let Some(stop) = stop {
                                store.stop_retries(&fresh_task, &stop, now)?;
                                return Ok(ReimportRetry::Stopped(stop));
                            }
                            let was_partial = fresh_task.status == TaskStatus::Partial;
                            match store.begin_auto_reimport(&source_task.id, &attempt_id, now)? {
                                ReimportStart::Begun => {
                                    let refreshed_task =
                                        store.get_task(&source_task.id)?.unwrap_or(fresh_task);
                                    let Some(refreshed_attempt) = store.get_attempt(&attempt_id)?
                                    else {
                                        return Ok(ReimportRetry::FilesGone);
                                    };
                                    Ok(ReimportRetry::Begun {
                                        task: Box::new(refreshed_task),
                                        attempt: Box::new(refreshed_attempt),
                                        was_partial,
                                    })
                                }
                                ReimportStart::FilesGone => Ok(ReimportRetry::FilesGone),
                                ReimportStart::NotReimportable => Ok(ReimportRetry::Skip),
                            }
                        })
                        .await;
                    match reimport {
                        Some(ReimportRetry::Begun {
                            task: refreshed_task,
                            attempt: refreshed_attempt,
                            was_partial,
                        }) => {
                            tracing::info!(
                                task_id = %refreshed_task.id,
                                retry_count = refreshed_task.retry_count,
                                "download auto-retry reimporting preserved files"
                            );
                            self.spawn_landing(
                                slot,
                                *refreshed_task,
                                *refreshed_attempt,
                                source,
                                handle,
                                Origin::Reimport { was_partial },
                            );
                            continue;
                        }
                        Some(ReimportRetry::Stopped(stop)) => {
                            drop(slot);
                            tracing::info!(
                                task_id = %task.id,
                                ?stop,
                                "download auto-retry stopped: the album is already on its way or in"
                            );
                            continue;
                        }
                        Some(ReimportRetry::Skip) | None => {
                            drop(slot);
                            continue;
                        }
                        Some(ReimportRetry::FilesGone) => {
                            drop(slot);
                        }
                    }
                }
            }
            // One automatic retry for unavailable or unsuitable sources:
            // a person's retry_now always works, this pass does not.
            if !source_class_allows_retries(task.outcome_code.as_ref(), task.retry_count) {
                continue;
            }
            let Some(row) = successor_row(&task) else {
                continue;
            };
            let successor = row.id.clone();
            let source = task.clone();
            // A library that cannot be read fails the step: the task waits
            // for the next pass, never retried as if the album were absent.
            let retried = self
                .step("downloads.retry", move |store| {
                    // A cancel since the read stopped its retries.
                    let still_failed = store.get_task(&source.id)?.is_some_and(|task| {
                        matches!(task.status, TaskStatus::Failed | TaskStatus::Partial)
                    });
                    if !still_failed {
                        return Ok(Retried::Nothing);
                    }
                    // A held file of the ask gates every task for it:
                    // re-downloading a held track loops.
                    if crate::held::store::HeldRows::new(store.conn()).ask_holds(&source.id)? {
                        return Ok(Retried::Nothing);
                    }
                    // One live download per album: another one already
                    // fetching it, of any owner or origin, or the library
                    // already holding it, ends the retries.
                    let stop = match store.live_twin(&source.id)? {
                        Some(live) => Some(RetryStop::Downloading(live)),
                        None => store
                            .retry_already_held(&source)?
                            .then_some(RetryStop::InLibrary),
                    };
                    if let Some(stop) = stop {
                        store.stop_retries(&source, &stop, now)?;
                        return Ok(Retried::Stopped(stop));
                    }
                    // The request follows its download onto the retry.
                    Ok(if store.spawn_successor(&source, &row, now, false)? {
                        Retried::Spawned
                    } else {
                        Retried::Nothing
                    })
                })
                .await;
            match retried {
                Some(Retried::Spawned) => tracing::info!(
                    task_id = %task.id,
                    successor = %successor,
                    "download auto-retry spawned"
                ),
                Some(Retried::Stopped(stop)) => tracing::info!(
                    task_id = %task.id,
                    ?stop,
                    "download auto-retry stopped: the album is already on its way or in"
                ),
                Some(Retried::Nothing) | None => {}
            }
        }
    }

    /// Close failed album tasks the retry pass never looks at again, once
    /// the library holds their album: the ones past the retry ceiling and
    /// the ones a newer task superseded. They would otherwise stay failed
    /// for good when the album arrived another way, and Clear leaves them.
    /// Runs in the hourly slot: it only matters after such an arrival.
    pub(super) async fn settle_pass(&self, pass: &Pass) {
        let now = pass.now;
        let max = i64::from(pass.config.retry.auto_retry_max());
        if max == 0 {
            return;
        }
        let settleable = match self.journal.read_settleable(max).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "settleable download read failed");
                return;
            }
        };
        for task in settleable {
            let source = task.clone();
            let settled = self
                .step("downloads.settle", move |store| {
                    // A cancel or a retry since the read settled it already.
                    let still_failed = store
                        .get_task(&source.id)?
                        .is_some_and(|task| task.status == TaskStatus::Failed);
                    // A held file of the task itself waits for a person;
                    // another task's held copy does not keep this one open.
                    if !still_failed
                        || crate::held::store::HeldRows::new(store.conn())
                            .holds_own_file(&source.id)?
                        || !store.retry_already_held(&source)?
                    {
                        return Ok(false);
                    }
                    store.stop_retries(&source, &RetryStop::InLibrary, now)
                })
                .await;
            if settled == Some(true) {
                tracing::info!(
                    task_id = %task.id,
                    "failed download settled: the library holds this album"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_class_retries_stop_after_one() {
        // Unavailable or unsuitable sources spend their one automatic retry.
        assert!(source_class_allows_retries(Some(&Reason::NoSource), 0));
        assert!(!source_class_allows_retries(Some(&Reason::NoSource), 1));
        assert!(!source_class_allows_retries(
            Some(&Reason::NothingAllowed),
            1
        ));
        assert!(!source_class_allows_retries(Some(&Reason::WeakMatch), 1));
        assert!(!source_class_allows_retries(Some(&Reason::NoSource), 5));
    }

    #[test]
    fn transient_outcomes_keep_the_ladder() {
        assert!(source_class_allows_retries(
            Some(&Reason::DownloadFailed),
            1
        ));
        assert!(source_class_allows_retries(Some(&Reason::SourceFailed), 2));
        assert!(source_class_allows_retries(Some(&Reason::Corrupt), 3));
        assert!(source_class_allows_retries(None, 1));
    }
}
