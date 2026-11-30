//! The orphan sweep: complete-dir debris with no owner is removed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use super::{DownloadWorker, Pass};
use crate::downloads::orphans::{OrphanDecision, OrphanEvidence, evaluate_orphan, job_name_parts};
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{OrphanOwnership, SourceHandle};
use crate::landing::confine::{self, DownloadsFolder, Place};

/// Deepest subfolder below a complete-dir root that the orphan sweep enters
/// (for category subfolders such as `<mount>/music/droppedneedle-...`).
const MAX_ORPHAN_DEPTH: usize = 3;

/// Maximum directory entries examined per complete-dir root in one sweep.
const MAX_ORPHAN_ENTRIES: usize = 4096;

/// Pure removal gate: the folder must sit strictly under the walked
/// root and must not be a symlink.
fn orphan_remove_allowed(root: &Path, path: &Path, is_symlink: bool) -> bool {
    !is_symlink && path != root && path.starts_with(root)
}

impl DownloadWorker {
    /// Walk the complete dirs and remove proven debris. Every ambiguous
    /// answer keeps the folder.
    pub(super) async fn orphan_pass(&self, pass: &Pass) {
        for (source_tag, root) in &pass.config.orphan_roots {
            self.orphan_root(pass, source_tag, root).await;
        }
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
