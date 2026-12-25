//! Apply: carry out one album's finding from a ready report, inside the
//! caller's transaction. Nothing happens to an album that changed since it
//! was checked; its finding turns stale with `STALE_SUBJECT`.
//!
//! - `safe_detach` removes the failed automatic match through the edition
//!   module's detach, which keeps an undo, and queues the album to be
//!   matched again.

use rusqlite::Transaction;

use super::models::{ApplyResult, FindingCode, FindingState};
use super::store::{self, OpenFinding};
use crate::identify::queue::queue_retry;
use crate::jobs::WorkState;
use crate::jobs::models::OperationError;

/// Reason an album's match state carries after a recheck detached it.
pub const DETACH_REASON: &str = "IDENTITY_FAILED_RECHECK";

/// Why Apply left an album whose finding does not decode.
const FINDING_UNREADABLE: &str = "FINDING_UNREADABLE";

/// Apply the finding for one claimed album and close its work item.
#[allow(clippy::too_many_arguments)]
pub fn apply_album(
    tx: &Transaction<'_>,
    job_id: &str,
    worker: &str,
    ordinal: i64,
    album_id: &str,
    actor: Option<&str>,
    now: f64,
) -> Result<(), OperationError> {
    let finding = match store::open_finding(tx, job_id, album_id)? {
        Some(Ok(finding)) => Some(finding),
        // Logged where it was read; the finding stays open.
        Some(Err(_)) => {
            store::finish_work(
                tx,
                job_id,
                worker,
                ordinal,
                WorkState::Failed,
                Some(FINDING_UNREADABLE),
                None,
                now,
            )?;
            return Ok(());
        }
        None => None,
    };
    let outcome = match &finding {
        Some(finding) if store::guard_holds(tx, album_id, finding.payload.guard.as_ref())? => {
            apply_finding(tx, job_id, album_id, finding, actor, now)?
        }
        _ => None,
    };
    match (finding, outcome) {
        (Some(finding), Some(result)) => {
            store::settle_finding(tx, &finding.id, FindingState::Applied, result, now)?;
            store::finish_work(
                tx,
                job_id,
                worker,
                ordinal,
                WorkState::Succeeded,
                None,
                None,
                now,
            )?;
        }
        (finding, _) => {
            let stale = ApplyResult::StaleSubject;
            if let Some(finding) = finding {
                store::settle_finding(tx, &finding.id, FindingState::Stale, stale, now)?;
            }
            store::finish_work(
                tx,
                job_id,
                worker,
                ordinal,
                WorkState::Skipped,
                Some(stale.as_str()),
                None,
                now,
            )?;
        }
    }
    Ok(())
}

/// The change itself. `None` when the album no longer takes it, or the
/// finding is not one Apply acts on.
fn apply_finding(
    tx: &Transaction<'_>,
    job_id: &str,
    album_id: &str,
    finding: &OpenFinding,
    actor: Option<&str>,
    now: f64,
) -> Result<Option<ApplyResult>, OperationError> {
    match finding.finding_code {
        FindingCode::SafeDetach => {
            let detached = crate::identity::remove(
                tx,
                album_id,
                crate::identity::Removal::Repair {
                    reason: DETACH_REASON,
                    actor,
                    job_id: Some(job_id),
                },
                now,
            )?;
            // Matched again even when its files were identified before:
            // the detach's undo is carried through this identification.
            if detached.is_some() {
                queue_retry(tx, album_id, actor, crate::clock::ms(now))?;
            }
            Ok(detached.map(|_| ApplyResult::Detached))
        }
        FindingCode::Valid
        | FindingCode::ManualIdentity
        | FindingCode::NeedsReview
        | FindingCode::Unverifiable
        | FindingCode::Stale
        | FindingCode::Ready
        | FindingCode::MappingReady
        | FindingCode::ExactReleaseRequired
        | FindingCode::ExactReleaseSuggested
        | FindingCode::ExactReleaseAutoAccepted => Ok(None),
    }
}
