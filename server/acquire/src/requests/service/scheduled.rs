//! Release-day request scheduling, waiting-queue admission, and early-search
//! overrides.
//!
//! Unreleased albums submitted with a strictly future release date (`YYYY-MM-DD`
//! or future `YYYY-MM`) are held in `status = 'queued'` with `scheduled_for`
//! set (or `awaiting_approval` for plain users until approved). They consume no
//! quota and start no downloads until release day (00:00 UTC), when the
//! zero-polling `scheduled-requests` supervisor loop admits them through
//! [`RequestsService::start_due_scheduled`]. Owners and admins can override the
//! hold at any time via [`RequestsService::dispatch_scheduled_now`].

use droppedneedle_auth::Principal;
use droppedneedle_kernel::events::{AutoDownloadEnqueued, UserNotice};

use super::decisions::Decided;
use super::held_add::{Held, held_for};
use super::recovery::Revived;
use super::{Dispatched, RequestsService, dispatch_fault, record_title, stored_dispatch};
use crate::dispatch::{DispatchError, DispatchOrigin};
use crate::requests::auth::auto_approves;
use crate::requests::error::RequestsError;
use crate::requests::ledger::{RequestRecord, RequestStatus, WatchOutcome, validate_mbid};
use crate::requests::models::{RequestKind, WaitingReason};
use crate::requests::quota::QuotaLedger;

/// How long a pending row may go without a task before the waiting pass
/// takes it for one that lost its dispatch.
const STALLED_START_SECS: u64 = 300;

/// Format `unix_secs` as UTC `YYYY-MM-DD`; falls back to `1970-01-01` for
/// timestamps outside `time`'s supported range.
pub(crate) fn today_utc(unix_secs: i64) -> String {
    let date = time::OffsetDateTime::from_unix_timestamp(unix_secs)
        .map_or(time::OffsetDateTime::UNIX_EPOCH.date(), |at| at.date());
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// Parse an exact UTC `YYYY-MM-DD` date into unix seconds at `00:00:00 UTC`.
pub(crate) fn parse_utc_midnight(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i32 = raw[..4].parse().ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let month = time::Month::try_from(raw[5..7].parse::<u8>().ok()?).ok()?;
    let day: u8 = raw[8..10].parse().ok()?;
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    Some(date.with_hms(0, 0, 0).ok()?.assume_utc().unix_timestamp())
}

/// Normalize a MusicBrainz release date (`YYYY-MM-DD` or `YYYY-MM`) to a
/// canonical UTC `YYYY-MM-DD` schedule date if and only if it is strictly
/// after `today_utc` (`YYYY-MM-DD`).
///
/// - Exact `YYYY-MM-DD`: validated as a real Gregorian calendar date via
///   `time::Date::from_calendar_date` (rejects `"2027-02-30"`).
/// - Partial `YYYY-MM`: normalized to the first of that month (`YYYY-MM-01`),
///   matching the earliest possible day the album could release.
/// - Year-only `YYYY`, empty, malformed, or `<= today_utc`: returns `None`.
pub(crate) fn normalize_future_release_date(raw: Option<&str>, today_utc: &str) -> Option<String> {
    let trimmed = raw?.trim();
    let bytes = trimmed.as_bytes();
    let (year, month, day) = match bytes.len() {
        10 if bytes[4] == b'-' && bytes[7] == b'-' => (
            trimmed[..4].parse::<i32>().ok()?,
            trimmed[5..7].parse::<u8>().ok()?,
            trimmed[8..10].parse::<u8>().ok()?,
        ),
        7 if bytes[4] == b'-' => (
            trimmed[..4].parse::<i32>().ok()?,
            trimmed[5..7].parse::<u8>().ok()?,
            1,
        ),
        _ => return None,
    };
    if !(1..=9999).contains(&year) {
        return None;
    }
    let month_enum = time::Month::try_from(month).ok()?;
    let date = time::Date::from_calendar_date(year, month_enum, day).ok()?;
    let canonical = format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    );
    (canonical.as_str() > today_utc).then_some(canonical)
}

impl RequestsService {
    /// Wake the scheduled-requests supervisor loop after scheduling, approving,
    /// overriding, or cancelling a scheduled request.
    pub(super) fn wake_scheduled(&self) {
        self.scheduled_wake
            .send_modify(|counter| *counter = counter.wrapping_add(1));
    }

    /// Earliest UTC release date (`YYYY-MM-DD`) among active scheduled rows.
    pub async fn next_scheduled_date(&self) -> Result<Option<String>, RequestsError> {
        self.store.next_scheduled_date().await
    }

    /// Admit up to `limit` scheduled requests whose `scheduled_for <= today`
    /// (UTC `YYYY-MM-DD`). Each due row clears `scheduled_for = NULL` behind
    /// its generation CAS before admission so a full quota/storage cap leaves
    /// it in normal quota-waiting `queued` state instead of hot-looping.
    pub async fn start_due_scheduled(
        &self,
        today: &str,
        now: u64,
        limit: usize,
    ) -> Result<usize, RequestsError> {
        let due = self.store.due_scheduled(today, limit).await?;
        let mut processed = 0_usize;
        for row in due {
            let account = match row.user_id.as_deref() {
                Some(owner) => self.store.account_of(owner).await?,
                None => None,
            };
            let (Some(owner), Some(account)) = (row.user_id.clone(), account) else {
                tracing::info!(
                    key = %row.key,
                    "scheduled request has no owner; cancelling it"
                );
                if let Err(error) = self
                    .store
                    .update_status(
                        row.kind,
                        &row.key,
                        RequestStatus::Cancelled,
                        Some(now),
                        Some(row.generation),
                    )
                    .await
                {
                    tracing::warn!(
                        key = %row.key,
                        ?error,
                        "ownerless scheduled request cancel failed"
                    );
                }
                processed += 1;
                continue;
            };

            if row.kind == RequestKind::Album {
                match held_for(
                    &self.library,
                    RequestKind::Album,
                    std::slice::from_ref(&row.key),
                )
                .await
                {
                    Ok(held) if held.values().any(Held::complete) => {
                        if let Err(error) = self
                            .store
                            .settle_in_library(&row.key, WatchOutcome::InLibrary, now)
                            .await
                        {
                            tracing::warn!(
                                key = %row.key,
                                ?error,
                                "scheduled request already in library could not settle"
                            );
                        } else {
                            self.notify_requesters_changed(&row);
                        }
                        processed += 1;
                        continue;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(
                            key = %row.key,
                            ?error,
                            "held check failed for due scheduled request; continuing"
                        );
                    }
                }
            }

            let Some(cleared) = self
                .store
                .clear_scheduled_for(row.kind, &row.key, row.generation)
                .await?
            else {
                continue;
            };
            let principal = Principal::acting_for(
                owner,
                account.role(),
                account.library(),
                cleared.requested_by_name.clone(),
            );
            if let Err(error) = self.start_one(&cleared, &principal, now).await {
                tracing::warn!(
                    key = %cleared.key,
                    ?error,
                    "due scheduled request could not start immediately"
                );
            }
            self.notify_requesters_changed(&cleared);
            processed += 1;
        }
        Ok(processed)
    }

    /// Override release-day holding on one scheduled album request and search
    /// immediately. Non-members get `404`, non-owner co-requesters get `403`,
    /// unapproved or non-scheduled rows get `409`, and quota/storage limits
    /// are checked before clearing `scheduled_for`.
    pub async fn dispatch_scheduled_now(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<Decided, RequestsError> {
        let (decided, _) = self.dispatch_scheduled_now_inner(principal, mbid).await?;
        Ok(decided)
    }

    /// Shared implementation for `POST .../dispatch-now` and `search_now: true`
    /// duplicate intake, returning the decision and optional linked task id.
    pub(super) async fn dispatch_scheduled_now_inner(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<(Decided, Option<String>), RequestsError> {
        let mbid = validate_mbid(mbid)?;
        self.require_member(principal, RequestKind::Album, &mbid)
            .await?;
        let Some(record) = self.store.get(RequestKind::Album, &mbid).await? else {
            return Err(RequestsError::NotFound);
        };
        if !principal.is_admin() && record.user_id.as_deref() != Some(principal.user_id()) {
            return Err(RequestsError::Forbidden {
                message: "Only the requester or an admin can search early".to_owned(),
            });
        }
        if record.status == RequestStatus::AwaitingApproval {
            return Err(RequestsError::Conflict {
                message: "This request needs approval first".to_owned(),
            });
        }
        if !record.is_scheduled() {
            return Err(RequestsError::Conflict {
                message: "This request is not scheduled for a future release".to_owned(),
            });
        }

        // Settle cleanly if the album already arrived in the library.
        self.retry_door(RequestKind::Album, &mbid).await?;

        // Check storage admission BEFORE mutating, then atomically check
        // quota, clear `scheduled_for`, move `queued -> pending` behind the
        // generation CAS, and restamp asks on the foreground writer lane so a
        // quota refusal leaves the scheduled hold intact with zero TOCTOU.
        self.quota
            .check_storage_admission(principal.user_id(), principal.role(), DispatchOrigin::User)
            .await?;

        let now = self.now_epoch();
        let gate = self
            .quota
            .request_gate(principal.user_id(), principal.role(), 1)?;
        let Some(admitted) = self
            .store
            .claim_scheduled_dispatch(
                RequestKind::Album,
                &mbid,
                principal.user_id(),
                gate,
                record.generation,
                now,
            )
            .await?
            .map_err(|refusal| QuotaLedger::refusal(&refusal))?
        else {
            self.wake_scheduled();
            return Ok((Decided::Changed, None));
        };
        let owner = admitted
            .user_id
            .clone()
            .unwrap_or_else(|| principal.user_id().to_owned());
        let request = stored_dispatch(&admitted, DispatchOrigin::User, &owner);
        match self
            .dispatch_and_link(admitted.kind, &admitted.key, &request, admitted.generation)
            .await?
        {
            Dispatched::Linked(task_id) => {
                self.notify_requesters_changed(&admitted);
                self.wake_scheduled();
                Ok((
                    Decided::DispatchedNow {
                        title: record_title(&admitted),
                    },
                    Some(task_id),
                ))
            }
            Dispatched::Stale => {
                self.wake_scheduled();
                Ok((Decided::Changed, None))
            }
            Dispatched::Failed(DispatchError::Busy { operation }) => {
                self.wait_to_start(&admitted).await?;
                Err(RequestsError::Busy { operation })
            }
            Dispatched::Failed(cause) => {
                self.wait_to_start(&admitted).await?;
                Err(dispatch_fault(cause))
            }
        }
    }

    /// Start every waiting row (one waiting for quota room, or one a busy
    /// database kept from starting) whose owner has room now. Answers the
    /// follow rows started, with their tasks, for the follower's notice. A
    /// row whose owner no longer exists is cancelled. One row's failure is
    /// logged and leaves the others to run.
    pub async fn start_waiting(
        &self,
        now: u64,
    ) -> Result<Vec<(RequestRecord, String)>, RequestsError> {
        let mut started = Vec::new();
        // A busy database can leave a row pending with no task. Once it is
        // older than any dispatch would take, it gets the task it lost.
        let stalled = self
            .store
            .stalled_starts(now.saturating_sub(STALLED_START_SECS))
            .await?;
        for record in stalled {
            match self.revive(&record).await {
                Ok(Some(Revived::Relinked(task_id) | Revived::Redispatched(task_id)))
                    if record.origin == DispatchOrigin::Follow =>
                {
                    started.push((record, task_id));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(key = %record.key, ?error, "stalled request could not start");
                }
            }
        }
        for (record, account) in self.store.waiting_for_quota().await? {
            let (Some(owner), Some(account)) = (record.user_id.clone(), account) else {
                tracing::info!(key = %record.key, "waiting request has no owner; cancelling it");
                if let Err(error) = self
                    .store
                    .update_status(
                        record.kind,
                        &record.key,
                        RequestStatus::Cancelled,
                        Some(now),
                        Some(record.generation),
                    )
                    .await
                {
                    tracing::warn!(key = %record.key, ?error, "ownerless request cancel failed");
                }
                continue;
            };
            let principal = Principal::acting_for(
                owner,
                account.role(),
                account.library(),
                record.requested_by_name.clone(),
            );
            match self.start_one(&record, &principal, now).await {
                Ok(Some(task_id)) if record.origin == DispatchOrigin::Follow => {
                    started.push((record, task_id));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(key = %record.key, ?error, "waiting request could not start");
                }
            }
        }
        Ok(started)
    }

    /// Start one row waiting for quota room when `principal` has room
    /// for one more ask: the owner, or a person whose own ask joined it.
    /// Answers the task, or `None` while it still waits. A download that
    /// cannot be queued (a busy database included) puts the row back to
    /// waiting, never failed.
    pub(super) async fn start_one(
        &self,
        record: &RequestRecord,
        principal: &Principal,
        now: u64,
    ) -> Result<Option<String>, RequestsError> {
        if self.waiting_reason_for(principal, now).await?.is_some() {
            return Ok(None);
        }
        let gate = self
            .quota
            .request_gate(principal.user_id(), principal.role(), 1)?;
        let Some(admitted) = self
            .store
            .admit_waiting(record.kind, &record.key, principal.user_id(), gate, now)
            .await?
        else {
            return Ok(None);
        };
        let owner = admitted.user_id.clone().unwrap_or_default();
        let request = stored_dispatch(&admitted, admitted.origin, &owner);
        match self
            .dispatch_and_link(admitted.kind, &admitted.key, &request, admitted.generation)
            .await?
        {
            Dispatched::Linked(task_id) => Ok(Some(task_id)),
            Dispatched::Stale => Err(RequestsError::internal(&format_args!(
                "waiting request lost its generation for {}",
                admitted.key
            ))),
            Dispatched::Failed(cause) => {
                self.wait_to_start(&admitted).await?;
                Err(dispatch_fault(cause))
            }
        }
    }

    /// Put a row whose download could not be queued back to waiting. When
    /// the database is too busy for that too, the row stays pending with
    /// no task: the waiting pass and startup recovery both start it.
    pub(super) async fn wait_to_start(&self, record: &RequestRecord) -> Result<(), RequestsError> {
        match self
            .store
            .requeue_waiting(record.kind, &record.key, record.generation)
            .await
        {
            Ok(_) => Ok(()),
            Err(RequestsError::Busy { operation }) => {
                tracing::info!(
                    key = %record.key,
                    %operation,
                    "database busy; the request stays pending"
                );
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Start a waiting row `principal` joined, as [`Self::start_one`]. A
    /// followed artist's release started by someone else's ask tells its
    /// follower, as the follow poll would.
    pub(super) async fn start_joined(
        &self,
        record: &RequestRecord,
        principal: &Principal,
        now: u64,
    ) -> Result<Option<String>, RequestsError> {
        let started = self.start_one(record, principal, now).await?;
        if let (Some(task_id), Some(owner)) = (&started, record.user_id.as_deref())
            && record.origin == DispatchOrigin::Follow
            && owner != principal.user_id()
        {
            self.events.notify(
                owner,
                UserNotice::AutoDownloadEnqueued(AutoDownloadEnqueued {
                    artist_mbid: record.artist_mbid.clone().unwrap_or_default(),
                    artist_name: record.artist_name.clone(),
                    release_group_mbid: record.key.clone(),
                    title: record.album_title.clone(),
                    task_id: task_id.clone(),
                }),
            );
        }
        Ok(started)
    }

    /// Start the waiting rows of `keys` (`kind`) a batch ask by `principal`
    /// joined, when `principal` needs no approval. One row's failure is
    /// logged and leaves the others to run.
    pub(super) async fn start_joined_keys(
        &self,
        principal: &Principal,
        kind: RequestKind,
        keys: &[String],
    ) {
        if !auto_approves(principal.role()) {
            return;
        }
        let now = self.now_epoch();
        for key in keys {
            let started = match self.store.get(kind, key).await {
                Ok(Some(row)) if row.waits_for_quota() => {
                    self.start_joined(&row, principal, now).await
                }
                Ok(_) => Ok(None),
                Err(error) => Err(error),
            };
            if let Err(error) = started {
                tracing::warn!(%key, ?error, "joined waiting request could not start");
            }
        }
    }

    /// What keeps `principal` from one more ask now: the request count
    /// for the window (read first, as it is the cheaper check), then the
    /// storage budget and library cap. `None` when there is room.
    pub(super) async fn waiting_reason_for(
        &self,
        principal: &Principal,
        now: u64,
    ) -> Result<Option<WaitingReason>, RequestsError> {
        if let Some(gate) = self
            .quota
            .request_gate(principal.user_id(), principal.role(), 1)?
        {
            let used = self
                .quota
                .count_in_window(principal.user_id(), gate.window_days, now)
                .await?;
            if used.saturating_add(gate.new_requests) > gate.limit {
                return Ok(Some(WaitingReason::RequestQuotaFull));
            }
        }
        if !self.storage_room(principal).await? {
            return Ok(Some(WaitingReason::StorageFull));
        }
        Ok(None)
    }

    /// Whether `principal`'s storage budget and the library cap leave
    /// room for one more album.
    pub(super) async fn storage_room(&self, principal: &Principal) -> Result<bool, RequestsError> {
        match self
            .quota
            .check_storage_admission(
                principal.user_id(),
                principal.role(),
                DispatchOrigin::Follow,
            )
            .await
        {
            Ok(()) => Ok(true),
            Err(RequestsError::StorageFull { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{normalize_future_release_date, parse_utc_midnight, today_utc};

    #[test]
    fn normalize_future_dates_handles_exact_partial_and_invalid() {
        assert_eq!(
            normalize_future_release_date(Some("2027-10-16"), "2026-12-27").as_deref(),
            Some("2027-10-16")
        );
        assert_eq!(
            normalize_future_release_date(Some("2027-03"), "2026-12-27").as_deref(),
            Some("2027-03-01")
        );
        assert_eq!(
            normalize_future_release_date(Some("2026-12"), "2026-12-27"),
            None
        );
        assert_eq!(
            normalize_future_release_date(Some("2024-06"), "2024-06-01"),
            None
        );
        assert_eq!(
            normalize_future_release_date(Some("2026-12-27"), "2026-12-27"),
            None
        );
        assert_eq!(
            normalize_future_release_date(Some("2027"), "2026-12-27"),
            None
        );
        assert_eq!(
            normalize_future_release_date(Some("2027-02-30"), "2026-12-27"),
            None
        );
        assert_eq!(normalize_future_release_date(None, "2026-12-27"), None);
    }

    #[test]
    fn parse_utc_midnight_round_trips_with_today_utc() {
        let ts = parse_utc_midnight("2027-10-16").expect("valid date");
        assert_eq!(today_utc(ts), "2027-10-16");
        assert_eq!(parse_utc_midnight("2027-02-30"), None);
        assert_eq!(parse_utc_midnight("2027-10"), None);
    }
}
