//! Production source adapters: slskd and the Usenet client behind the downloads
//! [`DownloadSource`](super::downloads::sources::DownloadSource) seam.
//!
//! Each adapter reads the task row from the shared journal, asks
//! [`Targets`] what the task fetches (its edition's tracklist; for a single
//! track, the album it is on and the wanted position), searches its own
//! side for the album, and enqueues one pick. slskd takes the best folder
//! against the tracklist (see [`super::slskd::folders`]) that is neither
//! blocklisted nor from a peer already tried for this task, and for a
//! single track enqueues only that track's file. Usenet takes the first
//! album release in tracklist order that is neither blocklisted nor
//! already tried by this task, and records its identity on the handle.
//! The worker journals the returned handle and polls it; on failover it
//! blocklists what the handle fetched and re-enqueues the task, which
//! walks to the next folder or release. Local faults are never
//! blocklisted.
//!
//! A task started from a manual search fetches the candidate the person
//! picked on its first attempt (see [`super::search_jobs`]), even one
//! outside the download settings, and marks that attempt's handle
//! `pinned`; failover then searches as usual. Each adapter also answers a
//! manual search with its ranked candidates, those outside the settings
//! last.

use std::collections::HashSet;
use std::sync::Arc;

use super::client_error::ClientError;
use super::downloads::journal::Journal;
use super::downloads::quarantine::Blocklist;
use super::downloads::source_tag::SourceTag;
use super::downloads::sources::SourceError;
use super::downloads::store::TaskRow;
use super::landing::ports::LandingLibrary;
use super::reason::Reason;
use super::target::{SearchTarget, TargetError, Targets};
use super::usenet::nzbget::NzbgetError;
use super::usenet::queue::UsenetError;
use super::usenet::sabnzbd::SabnzbdError;

mod leftovers;
mod slskd;
mod slskd_cleanup;
#[cfg(test)]
mod tests;
mod usenet;

pub use slskd::SlskdSource;
pub use usenet::UsenetSource;

// Re-exposed within `sources` so `leftovers.rs` can keep `use super::remote_leaf_key;`.
use slskd_cleanup::remote_leaf_key;

/// A refused request or an answer of the wrong shape is the client
/// rejecting this request; a refused key, a missing item, a rate limit, an
/// outage or an offline peer leaves the client unavailable for now.
pub(super) fn client_error(error: ClientError) -> SourceError {
    match &error {
        ClientError::BadRequest { .. } | ClientError::Decode { .. } => {
            SourceError::rejected(Reason::DownloadFailed, error.to_string())
        }
        ClientError::Auth { .. }
        | ClientError::Redirected { .. }
        | ClientError::NotFound { .. }
        | ClientError::RateLimited { .. }
        | ClientError::Unavailable { .. }
        | ClientError::PeerOffline { .. } => SourceError::Unavailable(error.to_string()),
    }
}

pub(super) fn usenet_error(error: UsenetError) -> SourceError {
    match error {
        UsenetError::Sabnzbd(error) => sab_error(error),
        UsenetError::Nzbget(error) => nzbget_error(error),
        // The person removed the client that took the job: nothing can
        // finish it, so the task moves on and is fetched again through the
        // client in use. Nothing counts against the release.
        UsenetError::ClientGone(_) => SourceError::rejected(Reason::MovedOn, error.to_string()),
    }
}

fn sab_error(error: SabnzbdError) -> SourceError {
    match error {
        SabnzbdError::Client(error) => client_error(error),
        SabnzbdError::RejectedNzb
        | SabnzbdError::RejectedNzbUrl
        | SabnzbdError::MissingNzbUrl
        | SabnzbdError::NzbGone
        | SabnzbdError::NzbTooLarge => {
            SourceError::rejected(Reason::DownloadFailed, error.to_string())
        }
        SabnzbdError::NzbPaced { retry_after } => SourceError::Paced {
            detail: error.to_string(),
            retry_after,
        },
        SabnzbdError::Api(_)
        | SabnzbdError::NzbRefused { .. }
        | SabnzbdError::AmbiguousIdentity
        | SabnzbdError::HostNotWhitelisted => SourceError::Unavailable(error.to_string()),
    }
}

fn nzbget_error(error: NzbgetError) -> SourceError {
    match error {
        NzbgetError::Client(error) => client_error(error),
        NzbgetError::RejectedNzb
        | NzbgetError::RejectedNzbUrl
        | NzbgetError::MissingNzbUrl
        | NzbgetError::NzbGone
        | NzbgetError::NzbTooLarge => {
            SourceError::rejected(Reason::DownloadFailed, error.to_string())
        }
        NzbgetError::NzbPaced { retry_after } => SourceError::Paced {
            detail: error.to_string(),
            retry_after,
        },
        NzbgetError::Api(_) | NzbgetError::NzbRefused { .. } | NzbgetError::AmbiguousIdentity => {
            SourceError::Unavailable(error.to_string())
        }
    }
}

/// One source's live blocklist; a journal that cannot be read is a local
/// fault.
pub(super) async fn blocklist(
    journal: &Journal,
    source: &SourceTag,
) -> Result<Blocklist, SourceError> {
    journal
        .read_blocklist(source, journal.db().now_unix_f64())
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))
}

/// What an automatic pick for `task` skips on one source: the blocklist
/// plus the copies a landing turned down for its album. A journal that
/// cannot be read is a local fault.
pub(super) async fn automatic_blocklist(
    journal: &Journal,
    task: &TaskRow,
    source: &SourceTag,
) -> Result<Blocklist, SourceError> {
    journal
        .read_automatic_blocklist(task, source, journal.db().now_unix_f64())
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))
}

/// The releases a task's attempts on one source already fetched.
pub(super) async fn tried_releases(
    journal: &Journal,
    task_id: &str,
    source: &SourceTag,
) -> Result<HashSet<String>, SourceError> {
    journal
        .read_tried_releases(task_id, source)
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))
}

/// Read one task row or fail the fetch as rejected (a fetch for a task
/// that no longer exists must not look like a client outage).
pub(super) async fn task_row(
    journal: &Arc<Journal>,
    task_id: &str,
) -> Result<TaskRow, SourceError> {
    let owned = task_id.to_owned();
    let lookup = owned.clone();
    journal
        .read_task(&lookup)
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))?
        .ok_or_else(|| {
            SourceError::rejected(Reason::NoSource, format!("unknown download task {owned}"))
        })
}

/// A lookup may outlive its task. Check the journal again before adding a client job.
pub(crate) async fn check_before_enqueue(
    journal: &Arc<Journal>,
    task_id: &str,
) -> Result<(), SourceError> {
    if task_row(journal, task_id).await?.status.is_terminal() {
        return Err(SourceError::rejected(
            Reason::Cancelled,
            "task cancelled before enqueue",
        ));
    }
    Ok(())
}

/// The task's search target, or why it cannot be worked out yet.
pub(super) async fn resolve_target(
    targets: &Targets,
    task: &TaskRow,
) -> Result<SearchTarget, SourceError> {
    targets.target(task).await.map_err(|error| match error {
        TargetError::Unavailable(reason) => SourceError::Unavailable(reason.to_string()),
        TargetError::LocalFault(detail) => SourceError::LocalFault(detail),
    })
}

/// Orphan ownership over the download journal, plus the library for the
/// state of the writes that put a task's files in place.
pub struct JournalOwnership {
    journal: Arc<Journal>,
    library: Arc<dyn LandingLibrary>,
}

impl JournalOwnership {
    /// Ownership lookups over the shared journal, asking `library` about
    /// the writes behind a task.
    pub fn new(journal: Arc<Journal>, library: Arc<dyn LandingLibrary>) -> Self {
        Self { journal, library }
    }

    /// True when any attempt journal still references this job.
    pub async fn has_cleanup_debt(
        &self,
        source: &str,
        task_id: &str,
        job_name: &str,
    ) -> Result<bool, SourceError> {
        // SABnzbd renames colliding complete-dir entries `<job>.<N>`; the
        // journal keeps the unsuffixed name, so strip the suffix first.
        let journal_name = job_name
            .rsplit_once('.')
            .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
            .map(|(head, _)| head)
            .unwrap_or(job_name)
            .to_owned();
        let source = source.to_owned();
        let task_id = task_id.to_owned();
        self.journal
            .read_cleanup_debt(&source, &task_id, &journal_name)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))
    }

    /// Owning task status, when the task row still exists.
    pub async fn task_status(&self, task_id: &str) -> Result<Option<String>, SourceError> {
        let task_id = task_id.to_owned();
        self.journal
            .read_task(&task_id)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))
            .map(|row| row.map(|task| task.status.as_str().to_owned()))
    }

    /// True when every publisher bundle for the task settled (or none exist).
    /// A journal that cannot be asked is not settled: the folder stays.
    pub async fn bundles_settled(&self, task_id: &str) -> Result<bool, SourceError> {
        match self.library.publish_settled(task_id).await {
            Ok(settled) => Ok(settled),
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "publish journal unreadable; the download folder is kept"
                );
                Ok(false)
            }
        }
    }
}
