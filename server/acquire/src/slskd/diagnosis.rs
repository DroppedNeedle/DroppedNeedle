//! Mount cross-check for slskd's finished downloads folder.
//!
//! Verifies that the configured downloads folder (including any `downloads_subpath`)
//! exists and can be read, then probes a newest-first sample of unique completed
//! transfers without emitting `WARN` log spam. An exact hit or an ambiguous set
//! of copies on disk proves the mount is wired to slskd's folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::http::SlskdHttp;
use super::locate::{LocateOutcome, Locator};
use super::models::SlskdTransfer;
use super::repository::{
    SlskdRepository, exact_transfer_path, is_completed_succeeded, transfer_recency,
};

/// How many newest unique completed transfers are checked via direct probes.
const DIAGNOSIS_SAMPLE: usize = 10;

/// How many newest unique completed transfers fall back to a whole-mount walk
/// when none of the direct probes hit.
const DIAGNOSIS_WALK_SAMPLE: usize = 3;

/// Mount cross-check outcome. Best-effort: diagnosing never raises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountDiagnosis {
    pub supported: bool,
    pub mount_readable: bool,
    pub completed_downloads: usize,
    pub mount_has_files: bool,
    pub resolvable_downloads: usize,
    pub ambiguous_downloads: usize,
    pub sampled_downloads: usize,
    pub client_downloads_dir: Option<String>,
}

impl<T: SlskdHttp> SlskdRepository<T> {
    /// Cross-check slskd's completed downloads against the configured mount.
    /// Best-effort: never raises.
    pub async fn diagnose_downloads_mount(&self) -> MountDiagnosis {
        let client_dir = self.configured_downloads_dir().await;
        let folder = self.downloads().clone();
        let resolved_mount = tokio::task::spawn_blocking(move || {
            let mount = folder.resolve().ok()?;
            if !mount.is_dir() {
                return None;
            }
            std::fs::read_dir(&mount).ok()?;
            Some(mount)
        })
        .await
        .ok()
        .flatten();
        let Some(mount) = resolved_mount else {
            return MountDiagnosis {
                supported: true,
                mount_readable: false,
                completed_downloads: 0,
                mount_has_files: false,
                resolvable_downloads: 0,
                ambiguous_downloads: 0,
                sampled_downloads: 0,
                client_downloads_dir: client_dir,
            };
        };

        let transfers = match self.client().get_all_downloads().await {
            Ok(transfers) => transfers,
            Err(_) => {
                return MountDiagnosis {
                    supported: true,
                    mount_readable: true,
                    completed_downloads: 0,
                    mount_has_files: false,
                    resolvable_downloads: 0,
                    ambiguous_downloads: 0,
                    sampled_downloads: 0,
                    client_downloads_dir: client_dir,
                };
            }
        };

        // Keep only completed-succeeded transfers, deduplicated to the latest
        // record per (username, normalized path), sorted newest-first.
        type LatestTransfer<'a> = ((i64, i64), usize, &'a SlskdTransfer);
        let mut latest_by_key: HashMap<(&str, String), LatestTransfer<'_>> = HashMap::new();
        for (index, transfer) in transfers.iter().enumerate() {
            if !is_completed_succeeded(transfer) {
                continue;
            }
            let key = (
                transfer.username.as_str(),
                exact_transfer_path(&transfer.filename),
            );
            let recency = transfer_recency(transfer);
            let replace = latest_by_key
                .get(&key)
                .is_none_or(|incumbent| recency >= incumbent.0);
            if replace {
                latest_by_key.insert(key, (recency, index, transfer));
            }
        }
        if latest_by_key.is_empty() {
            return MountDiagnosis {
                supported: true,
                mount_readable: true,
                completed_downloads: 0,
                mount_has_files: true,
                resolvable_downloads: 0,
                ambiguous_downloads: 0,
                sampled_downloads: 0,
                client_downloads_dir: client_dir,
            };
        }

        let mut unique: Vec<((i64, i64), usize, &SlskdTransfer)> =
            latest_by_key.into_values().collect();
        unique.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let completed_count = unique.len();

        let sample: Vec<(String, String, Option<i64>)> = unique
            .iter()
            .take(DIAGNOSIS_SAMPLE)
            .map(|(_, _, transfer)| {
                (
                    transfer.username.clone(),
                    transfer.filename.clone(),
                    (transfer.size > 0).then_some(transfer.size),
                )
            })
            .collect();
        let sampled_count = sample.len();

        let folder = self.downloads().clone();
        let incomplete_mount = self.incomplete_mount().cloned();
        let (resolvable, ambiguous, has_files) = tokio::task::spawn_blocking(move || {
            let locator = Locator::new(folder, incomplete_mount);
            let mut resolvable = 0;
            let mut ambiguous = 0;

            // Pass 1: cheap folder-scoped probes across up to DIAGNOSIS_SAMPLE newest transfers.
            for (username, filename, size) in &sample {
                match locator.diagnose_file(username, filename, *size, false) {
                    LocateOutcome::Found(_) => {
                        resolvable = 1;
                        break;
                    }
                    LocateOutcome::Ambiguous(_) => {
                        ambiguous = 1;
                        break;
                    }
                    LocateOutcome::BudgetExhausted | LocateOutcome::NotFound => {}
                }
            }

            // Pass 2: bounded whole-mount fallback on at most DIAGNOSIS_WALK_SAMPLE transfers.
            if resolvable == 0 && ambiguous == 0 {
                for (username, filename, size) in sample.iter().take(DIAGNOSIS_WALK_SAMPLE) {
                    match locator.diagnose_file(username, filename, *size, true) {
                        LocateOutcome::Found(_) => {
                            resolvable = 1;
                            break;
                        }
                        LocateOutcome::Ambiguous(_) => {
                            ambiguous = 1;
                            break;
                        }
                        LocateOutcome::BudgetExhausted | LocateOutcome::NotFound => {}
                    }
                }
            }

            let has_files = resolvable > 0 || ambiguous > 0 || mount_has_any_file(&mount);
            (resolvable, ambiguous, has_files)
        })
        .await
        .unwrap_or((0, 0, false));

        MountDiagnosis {
            supported: true,
            mount_readable: true,
            completed_downloads: completed_count,
            mount_has_files: has_files,
            resolvable_downloads: resolvable,
            ambiguous_downloads: ambiguous,
            sampled_downloads: sampled_count,
            client_downloads_dir: client_dir,
        }
    }
}

/// Whether the downloads mount holds any file: bounded DFS, stops at the first
/// hit. An unreadable or wrong-path mount returns false; that is the signal.
/// Sync filesystem I/O; the caller offloads it off the async runtime.
fn mount_has_any_file(mount: &Path) -> bool {
    let mount = match mount.canonicalize() {
        Ok(resolved) => resolved,
        Err(_) => return false,
    };
    if !mount.is_dir() {
        return false;
    }
    let mut stack = vec![mount.clone()];
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen = 0;
    while let Some(current) = stack.pop() {
        let current = match current.canonicalize() {
            Ok(resolved) => resolved,
            Err(_) => continue,
        };
        if !current.starts_with(&mount) || !current.is_dir() || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > 5000 {
                return true; // clearly not empty
            }
            let resolved = match entry.path().canonicalize() {
                Ok(resolved) => resolved,
                Err(_) => continue,
            };
            if !resolved.starts_with(&mount) {
                continue;
            }
            if resolved.is_file() {
                return true;
            }
            if resolved.is_dir() {
                stack.push(resolved);
            }
        }
    }
    false
}
