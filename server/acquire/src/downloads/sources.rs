//! Per-source fetch seam: the minimal traits the durable core needs.
//!
//! The slskd and usenet clients live in their own modules. This one defines
//! only the narrow surface downloads depend on (search, enqueue, poll,
//! landed, discard, abort). Source adapters implement
//! [`DownloadSource`]; the watchdog, recovery, and orphan logic below
//! never touch a client directly.

use std::future::Future;
use std::path::PathBuf;

use futures_util::future::BoxFuture;
use unicode_normalization::UnicodeNormalization as _;

use super::source_tag::SourceTag;
use crate::landing::Landed;
use crate::reason::Reason;
use crate::search_jobs::candidates::Candidate;
use crate::target::SearchTarget;

/// Client correlation handle: soulseek fills
/// username plus filenames (no batch id); usenet fills the job name before
/// enqueue so a crash between enqueue and journaling stays recoverable.
/// Serializes into the attempt journal's `handle_json` at enqueue time. The
/// leftover sweep adds one more key to the stored handle of a finished
/// Soulseek attempt, `leftovers_checked`, which this struct ignores.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceHandle {
    /// The source that holds the job.
    pub source: SourceTag,
    /// Soulseek peer username.
    pub username: String,
    /// Exact enqueued filenames.
    pub filenames: Vec<String>,
    /// Client job name.
    pub job_name: String,
    /// SABnzbd's own job id, once the add returned one. Polls and cleanup
    /// match on it so a job SABnzbd renamed is still found. Empty for
    /// soulseek handles.
    #[serde(default)]
    pub nzo_id: String,
    /// A plugin client's correlation token (the search result payload),
    /// handed back on every call. Empty for built-in sources.
    #[serde(default)]
    pub plugin_token: String,
    /// Advertised byte size of each file in `filenames` (same order), for
    /// locating the right copy and the size check at import. Empty when
    /// the source does not advertise sizes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<i64>,
    /// The identity of the Usenet or plugin release this attempt fetches,
    /// which a failover blocklists. Empty for soulseek handles, which are
    /// identified by peer and files.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub release_identity: String,
    /// This attempt fetches exactly the candidate a person picked (never a
    /// failover or a fallback search), so a quality waiver confirmed with
    /// that pick covers it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// This attempt took over an unfinished item already in the client's
    /// queue that no attempt of ours named (the admin's own download, or
    /// one a crash left unjournaled). Giving up never removes an adopted
    /// item from its client: discard and abort leave it there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
    /// Kernel wall-clock time (epoch milliseconds) when this attempt finished
    /// enqueuing at its client. Used to bound slskd `?includeRemoved=true`
    /// fallback records to this attempt's window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_at_ms: Option<i64>,
}

impl SourceHandle {
    /// An empty handle on `source`, for the caller to fill in.
    pub fn new(source: SourceTag) -> Self {
        Self {
            source,
            username: String::new(),
            filenames: Vec::new(),
            job_name: String::new(),
            nzo_id: String::new(),
            plugin_token: String::new(),
            sizes: Vec::new(),
            release_identity: String::new(),
            pinned: false,
            adopted: false,
            enqueued_at_ms: None,
        }
    }
}

/// Normalized Soulseek ownership scope for one file of a handle, used to keep
/// deferred cleanup off a peer folder still held by another active attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SoulseekScope {
    username: String,
    target: SoulseekTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SoulseekTarget {
    Folder {
        normalized_folder: String,
        leaf_folder: String,
    },
    BareFile(String),
}

/// Extract normalized `(username, folder | bare_file)` scopes from a Soulseek
/// handle. Non-Soulseek or empty-username handles yield an empty list.
pub(crate) fn soulseek_scopes(handle: &SourceHandle) -> Vec<SoulseekScope> {
    if handle.source != SourceTag::Soulseek {
        return Vec::new();
    }
    let username = handle.username.trim().to_lowercase();
    if username.is_empty() {
        return Vec::new();
    }
    let mut scopes: Vec<SoulseekScope> = Vec::new();
    for filename in &handle.filenames {
        let slashed = filename.replace('\\', "/");
        let (parent, basename) = match slashed.rsplit_once('/') {
            Some((parent, base)) => (parent, base),
            None => ("", slashed.as_str()),
        };
        let parent_parts: Vec<&str> = parent
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let target = if let Some(&leaf) = parent_parts.last() {
            let normalized_folder = parent_parts
                .join("/")
                .nfc()
                .collect::<String>()
                .to_lowercase();
            let leaf_folder = leaf.nfc().collect::<String>().to_lowercase();
            SoulseekTarget::Folder {
                normalized_folder,
                leaf_folder,
            }
        } else {
            let trimmed = basename.trim();
            if trimmed.is_empty() {
                continue;
            }
            SoulseekTarget::BareFile(trimmed.nfc().collect::<String>().to_lowercase())
        };
        let scope = SoulseekScope {
            username: username.clone(),
            target,
        };
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    scopes
}

/// True when two Soulseek handles share the same peer and either the same
/// normalized parent folder, matching sanitised leaf folder, or the same bare
/// filename.
pub(crate) fn soulseek_scopes_conflict(left: &[SoulseekScope], right: &[SoulseekScope]) -> bool {
    left.iter().any(|a| {
        right.iter().any(|b| {
            a.username == b.username
                && match (&a.target, &b.target) {
                    (
                        SoulseekTarget::Folder {
                            normalized_folder: af,
                            leaf_folder: al,
                        },
                        SoulseekTarget::Folder {
                            normalized_folder: bf,
                            leaf_folder: bl,
                        },
                    ) => af == bf || crate::slskd::locate::same_folder_name(al, bl),
                    (SoulseekTarget::BareFile(ab), SoulseekTarget::BareFile(bb)) => ab == bb,
                    _ => false,
                }
        })
    })
}

/// One poll's view of a transfer batch.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransferProgress {
    /// True once every transfer reached a client-terminal state.
    pub all_terminal: bool,
    /// True when every terminal transfer succeeded.
    pub all_succeeded: bool,
    /// At least one transfer is actively moving bytes right now.
    pub has_active_transfer: bool,
    /// Total bytes downloaded so far across the batch.
    pub downloaded_bytes: u64,
    /// Filenames that completed successfully.
    pub succeeded_filenames: Vec<String>,
    /// Rank in the peer's remote upload queue, when queued.
    pub queue_position_start: Option<i64>,
    /// Newest observed queue rank.
    pub queue_position_end: Option<i64>,
    /// Total bytes of the batch, when the client knows it.
    pub total_bytes: Option<u64>,
    /// Files in the batch (Soulseek counts audio tracks and Usenet counts jobs).
    pub files_total: u32,
    /// Files finished so far.
    pub files_completed: u32,
    /// Files the client gave up on.
    pub files_failed: u32,
    /// The client holds the batch in its own queue, behind other work,
    /// and has not started it: it exists, so it is not "never started".
    pub queued_at_client: bool,
}

/// What a source reports about already-materialized files.
#[derive(Debug, Clone, PartialEq)]
pub struct Materialization {
    /// The client's storage is reachable and healthy.
    pub mount_healthy: bool,
    /// `active` while the client still owns the job.
    pub state: String,
    /// Exact on-disk paths the client produced.
    pub paths: Vec<PathBuf>,
}

/// Source failures. Local faults (disk full, mount gone) must surface as
/// [`SourceError::LocalFault`] so callers retry with backoff instead of
/// blocklisting a healthy release.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The client endpoint is unreachable or refused auth.
    #[error("download client unavailable: {0}")]
    Unavailable(String),
    /// The source is at a cap or asked us to slow down: the release is
    /// fine, so nothing is held against it. `detail` is the text the log
    /// keeps; `retry_after` is the wait the source named, when it said.
    #[error("download client paced: {detail}")]
    Paced {
        /// Log text.
        detail: String,
        /// Seconds until the source takes requests again.
        retry_after: Option<u64>,
    },
    /// A local/environment fault: disk, mount, or permissions.
    #[error("local fault: {0}")]
    LocalFault(String),
    /// The source refused or failed the request itself: `reason` says
    /// why, `detail` is the text the log keeps.
    #[error("client rejected request: {detail}")]
    Rejected { reason: Reason, detail: String },
}

impl SourceError {
    /// The source refused for `reason`, with `detail` for the log.
    pub fn rejected(reason: impl Into<Reason>, detail: impl Into<String>) -> Self {
        Self::Rejected {
            reason: reason.into(),
            detail: detail.into(),
        }
    }
}

/// One download source: a client that searches, fetches and reports.
/// The worker holds every enabled source as `Arc<dyn DownloadSource>` in
/// the configured try order; manual search, the worker's look before a
/// grab and the wanted watcher all search through [`Self::search`].
pub trait DownloadSource: Send + Sync {
    /// Which source this is, as journaled on attempts and handles.
    fn tag(&self) -> SourceTag;

    /// The target album's candidates on this source, ranked and gated by
    /// the download policy (blocklist, quality, size, retention).
    fn search<'a>(
        &'a self,
        target: &'a SearchTarget,
    ) -> BoxFuture<'a, Result<Vec<Candidate>, SourceError>>;

    /// Enqueue the task's `candidate_index`-th pick on this source (the
    /// source picks; a manual pick goes first); returns the correlation
    /// handle.
    fn enqueue<'a>(
        &'a self,
        task_id: &'a str,
        candidate_index: i64,
    ) -> BoxFuture<'a, Result<SourceHandle, SourceError>>;

    /// Poll current progress for a handle.
    fn poll<'a>(
        &'a self,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<TransferProgress, SourceError>>;

    /// The files (or job folder) a finished handle produced, with the
    /// client's downloads folders the landing confines them to.
    fn landed<'a>(&'a self, handle: &'a SourceHandle)
    -> BoxFuture<'a, Result<Landed, SourceError>>;

    /// Remove transfer/history records after local cleanup is durable.
    /// Best-effort: callers log and continue on failure.
    fn discard<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>>;

    /// Abort a live batch. Returns false when nothing was running.
    fn abort<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>>;

    /// Whether a batch waits in a queue the client keeps for itself rather
    /// than at a peer or an indexer. A wait or a stall there says nothing
    /// against the copy, so it fails over without a blocklist.
    fn queue_is_local(&self) -> bool {
        false
    }

    /// Which of the source's clients holds a handle's job, when the source
    /// has more than one (Usenet: SABnzbd or NZBGet). Polls back off per
    /// client, so one client that is down holds up only its own jobs.
    fn client_of(&self, _handle: &SourceHandle) -> &'static str {
        ""
    }

    /// Whether the client still owns one job (orphan evidence). `None`
    /// means the source cannot tell, and the folder stays.
    fn job_active<'a>(&'a self, _handle: &'a SourceHandle) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async { None })
    }

    /// Client-side mount health for orphan evidence. `None` fails closed
    /// (the folder stays).
    fn mount_healthy<'a>(&'a self, _handle: &'a SourceHandle) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async { None })
    }

    /// Notify the source of an attempt failure so sources with per-peer state
    /// (such as Soulseek peer cooldowns) can demote the failing peer.
    fn note_attempt_failure(&self, _handle: &SourceHandle, _reason: Reason) {}

    /// Remove the files an earlier download of `settled` left that no
    /// attempt in `claimed` (by handle name or `claimed_paths` materialized on
    /// disk) can still read, when a copy with the same bytes stays. `settled`
    /// are the handles of attempts whose cleanup is done and whose landing read
    /// their files, `claimed` and `claimed_paths` those of every other attempt
    /// of the source. A source may stop early (even mid-download) to bound the
    /// work of one pass: it answers, for each of `settled` from the first that
    /// it finished checking, whether it checked the download through, and is
    /// handed the rest later. Failures are logged and leave the files; one
    /// after the files were read is answered `Failed`.
    fn sweep_leftovers<'a>(
        &'a self,
        settled: &'a [SourceHandle],
        _claimed: &'a [SourceHandle],
        _claimed_paths: &'a [PathBuf],
    ) -> BoxFuture<'a, Vec<LeftoverCheck>> {
        Box::pin(async move { vec![LeftoverCheck::Done; settled.len()] })
    }
}

/// How far the leftover sweep got with one finished download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftoverCheck {
    /// Every file it named was looked at, and nothing went wrong: the
    /// download is not looked at again.
    Done,
    /// A file it named was left out (a name another attempt holds, or a
    /// folder it could not list, or one with more entries than it walks), so
    /// it is looked at again later.
    Skipped,
    /// Its files were read, and then a copy could not be removed (the
    /// folder is read-only, say). Reading them again would not help, so the
    /// caller does not hand it over again until it starts anew.
    Failed,
}

/// Ownership lookups the orphan reconciler needs. Kept as a trait (rather
/// than store methods) because publisher-bundle state belongs to the
/// library module, not downloads.
pub trait OrphanOwnership: Send + Sync {
    /// True when any attempt journal still references this job.
    fn has_cleanup_debt(
        &self,
        source: &str,
        task_id: &str,
        job_name: &str,
    ) -> impl Future<Output = Result<bool, SourceError>> + Send;

    /// Owning task status, when the task row still exists.
    fn task_status(
        &self,
        task_id: &str,
    ) -> impl Future<Output = Result<Option<String>, SourceError>> + Send;

    /// True when every publisher bundle for the task settled (or none
    /// exist). Any other bundle state keeps the folder.
    fn bundles_settled(
        &self,
        task_id: &str,
    ) -> impl Future<Output = Result<bool, SourceError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A handle journaled before `adopted` existed decodes as not adopted
    /// and encodes back byte for byte; an adopted one keeps the flag.
    #[test]
    fn a_stored_handle_is_unchanged_by_the_adopted_flag() {
        let stored = r#"{"source":"usenet","username":"","filenames":[],"job_name":"droppedneedle-t1-0","nzo_id":"SABnzbd_nzo_1","plugin_token":"","release_identity":"usenet:dummy","pinned":true}"#;
        let handle: SourceHandle = serde_json::from_str(stored).expect("stored handle decodes");
        assert!(!handle.adopted);
        assert_eq!(serde_json::to_string(&handle).expect("encodes"), stored);

        let adopted = SourceHandle {
            adopted: true,
            ..handle
        };
        let text = serde_json::to_string(&adopted).expect("encodes");
        assert!(text.ends_with(r#""pinned":true,"adopted":true}"#), "{text}");
        let back: SourceHandle = serde_json::from_str(&text).expect("decodes");
        assert_eq!(back, adopted);
    }
}
