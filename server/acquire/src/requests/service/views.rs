//! Reads: the active list, history, the approval queue and wanted
//! watches, each row with its linked task's progress.

use std::collections::HashMap;

use super::RequestsService;
use crate::dispatch::{DispatchError, TaskView};
use crate::downloads::state::TaskStatus;
use crate::requests::batches::models::{
    ApprovalCard, ApprovalCardItem, ApprovalCardListResponse, BatchSource,
};
use crate::requests::batches::rfc3339;
use crate::requests::batches::store::BatchStore;
use crate::requests::error::RequestsError;
use crate::requests::ledger::{RequestRecord, RequestStatus, validate_mbid};
use crate::requests::models::{
    ActiveCountResponse, ActiveRequestsResponse, HistoryQuery, HistoryResponse, HistoryScope,
    REIMPORTABLE_FILTER, RequestItem, RequestKind, RequestTaskState, WaitingReason,
    WantedActionResponse, WantedItem, WantedRemovalResponse, WantedResponse, WantedRetryingItem,
};
use crate::requests::sqlite::{WatchChange, row_key};
use droppedneedle_auth::{Admin, Principal};

/// History page-size cap.
const HISTORY_MAX_PAGE_SIZE: u32 = 100;

/// Map a guarded watch change to the action reply.
fn watch_action(change: WatchChange) -> Result<WantedActionResponse, RequestsError> {
    match change {
        WatchChange::Done(watch) => Ok(WantedActionResponse {
            success: true,
            state: watch.state,
        }),
        WatchChange::NotFound => Err(RequestsError::NotFound),
        WatchChange::Fulfilled => Err(RequestsError::InvalidInput {
            message: "This watch is already fulfilled - re-request the album to watch it again"
                .to_owned(),
        }),
    }
}

impl From<&RequestRecord> for RequestItem {
    fn from(record: &RequestRecord) -> Self {
        Self {
            musicbrainz_id: record.key.clone(),
            artist_name: record.artist_name.clone(),
            album_title: record.album_title.clone(),
            artist_mbid: record.artist_mbid.clone(),
            year: record.year,
            cover_url: None,
            requested_at: record.requested_at,
            completed_at: record.completed_at,
            status: record.status,
            progress: None,
            size: None,
            size_remaining: None,
            waiting_reason: None,
            task_state: None,
            error_message: None,
            quality: None,
            protocol: None,
            user_id: record.user_id.clone(),
            requested_by_name: record.requested_by_name.clone(),
            reviewed_by_name: record.reviewed_by_name.clone(),
            reviewed_at: record.reviewed_at,
            in_library: None,
            task_id: record.task_id.clone(),
            can_reimport: None,
            album_version_only: None,
            request_kind: record.kind,
            origin: record.origin.into(),
            track_title: record.track_title.clone(),
            duration_seconds: record.duration_seconds,
            track_release_group_mbid: record.track_release_group_mbid.clone(),
            release_mbid: record.release_mbid.clone(),
            requester_count: record.requesters.len() as u32,
            scheduled_for: record.scheduled_for.clone(),
        }
    }
}

impl RequestsService {
    /// Live rows. Admins see every row unless `mine_only` is `true`; anyone
    /// else always sees only their own (including co-requested) rows.
    /// A read never writes: rows follow
    /// their tasks when the tasks settle.
    pub async fn active(
        &self,
        principal: &Principal,
        mine_only: bool,
    ) -> Result<ActiveRequestsResponse, RequestsError> {
        let owner = (mine_only || !principal.is_admin()).then_some(principal.user_id());
        let rows = self.store.active(owner, None).await?;
        let items = self.to_items(&rows).await;
        Ok(ActiveRequestsResponse {
            count: items.len() as u32,
            items,
        })
    }

    /// Live-row count for badges.
    pub async fn active_count(
        &self,
        principal: &Principal,
    ) -> Result<ActiveCountResponse, RequestsError> {
        let owner = (!principal.is_admin()).then_some(principal.user_id());
        Ok(ActiveCountResponse {
            count: self.store.active(owner, None).await?.len() as u32,
        })
    }

    /// Paged history. Admins see every row; anyone else sees their own minus
    /// dismissed rows.
    pub async fn history(
        &self,
        principal: &Principal,
        query: &HistoryQuery,
    ) -> Result<HistoryResponse, RequestsError> {
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query.page_size.unwrap_or(20);
        if page_size == 0 || page_size > HISTORY_MAX_PAGE_SIZE {
            return Err(RequestsError::InvalidInput {
                message: format!("page_size must be between 1 and {HISTORY_MAX_PAGE_SIZE}"),
            });
        }
        let sort = query.sort.as_deref().unwrap_or("newest");
        if !matches!(sort, "newest" | "oldest" | "status") {
            return Err(RequestsError::InvalidInput {
                message: "sort must be newest, oldest, or status".to_owned(),
            });
        }
        let kind = match query.kind.as_deref() {
            None => None,
            Some(value) => {
                Some(
                    RequestKind::parse(value).ok_or_else(|| RequestsError::InvalidInput {
                        message: "kind must be album or track".to_owned(),
                    })?,
                )
            }
        };
        // Reimporting is an admin action, so only admins filter on it.
        if query.status.as_deref() == Some(REIMPORTABLE_FILTER) && !principal.is_admin() {
            return Err(RequestsError::Forbidden {
                message: "Only admins can filter on reimportable requests".to_owned(),
            });
        }
        let scope = match (principal.is_admin(), query.requester) {
            (true, Some(requester)) => HistoryScope::Owner(principal.user_id(), requester),
            (true, None) => HistoryScope::All,
            (false, None) => HistoryScope::Member(principal.user_id()),
            (false, Some(_)) => {
                return Err(RequestsError::Forbidden {
                    message: "Only admins can filter request history by requester".to_owned(),
                });
            }
        };
        let offset = page.saturating_sub(1).saturating_mul(page_size);
        let (rows, total) = self
            .store
            .history(
                scope,
                kind,
                query.status.as_deref(),
                sort,
                offset,
                page_size,
            )
            .await?;
        let items = self.to_items(&rows).await;
        let total_pages = total.div_ceil(page_size).max(1);
        Ok(HistoryResponse {
            items,
            total,
            page,
            page_size,
            total_pages,
        })
    }

    /// Rows waiting for review that no approval card holds: a card's
    /// albums or songs are decided on the card.
    async fn single_approvals(&self) -> Result<Vec<RequestRecord>, RequestsError> {
        let on_cards = BatchStore::new(self.library.clone()).card_keys().await?;
        Ok(self
            .store
            .pending_approvals()
            .await?
            .into_iter()
            .filter(|row| !on_cards.contains(&row_key(row.kind, &row.key)))
            .collect())
    }

    /// Rows waiting for review, an approval card's left out.
    pub async fn pending_approvals(
        &self,
        _admin: &Admin,
    ) -> Result<ActiveRequestsResponse, RequestsError> {
        let rows = self.single_approvals().await?;
        let items = self.to_items(&rows).await;
        Ok(ActiveRequestsResponse {
            count: items.len() as u32,
            items,
        })
    }

    /// Pending-review badge count: album/track rows no card holds, each
    /// approval card as one, auto-download units, personal-mix rows and
    /// synced playlists asking for their requests.
    pub async fn pending_approval_count(
        &self,
        _admin: &Admin,
    ) -> Result<ActiveCountResponse, RequestsError> {
        let asks = self.single_approvals().await?.len() as u32;
        let cards = BatchStore::new(self.library.clone())
            .waiting_cards()
            .await?
            .len() as u32;
        let follows = self.follows.pending_units().await?;
        let mixes = self.mixes.pending_count().await?;
        let syncs = crate::spotify_sync::store::pending_grant_count(self.library.db())
            .await
            .map_err(|error| crate::requests::sqlite::lane_error("spotify_sync.pending", error))?;
        let adds = self.library_adds_people().await?;
        Ok(ActiveCountResponse {
            count: asks
                .saturating_add(cards)
                .saturating_add(adds)
                .saturating_add(follows)
                .saturating_add(mixes)
                .saturating_add(syncs),
        })
    }

    /// The approval cards, oldest first, each with its waiting albums or songs.
    pub async fn approval_cards(
        &self,
        _admin: &Admin,
    ) -> Result<ApprovalCardListResponse, RequestsError> {
        let batches = BatchStore::new(self.library.clone());
        let mut cards = Vec::new();
        for card in batches.waiting_cards().await? {
            let source = BatchSource::parse(&card.source).ok_or_else(|| {
                RequestsError::internal(&format_args!("unknown batch source {}", card.source))
            })?;
            let request_kind = RequestKind::parse(&card.request_kind).ok_or_else(|| {
                RequestsError::internal(&format_args!(
                    "unknown batch request_kind {}",
                    card.request_kind
                ))
            })?;
            let items: Vec<ApprovalCardItem> = batches
                .card_items(&card.batch_id)
                .await?
                .into_iter()
                .map(|item| {
                    let (title, album_title) = match request_kind {
                        RequestKind::Track => (
                            item.track_title
                                .filter(|title| !title.trim().is_empty())
                                .unwrap_or_else(|| item.album_name.clone()),
                            Some(item.album_name).filter(|name| !name.trim().is_empty()),
                        ),
                        RequestKind::Album => (item.album_name, None),
                    };
                    ApprovalCardItem {
                        cover_url: format!(
                            "/api/v3/covers/release-group/{}?size=250",
                            item.release_group_mbid
                        ),
                        musicbrainz_id: item.musicbrainz_id,
                        release_group_mbid: item.release_group_mbid,
                        title,
                        album_title,
                        artist_name: item.artist_name,
                        song_count: item.song_count,
                    }
                })
                .collect();
            if items.is_empty() {
                continue;
            }
            cards.push(ApprovalCard {
                id: card.batch_id,
                source,
                request_kind,
                name: card.name,
                requester_name: card.requester_name,
                created_at: rfc3339(card.created_at),
                waiting: u32::try_from(items.len()).unwrap_or(u32::MAX),
                items,
            });
        }
        Ok(ApprovalCardListResponse {
            cards,
            library_adds: self.library_adds_cards().await?,
        })
    }

    /// Wanted watches plus the still-retrying set. Admins see every row.
    pub async fn wanted(&self, principal: &Principal) -> Result<WantedResponse, RequestsError> {
        let is_admin = principal.is_admin();
        let watches = self
            .wanted
            .watches_for(principal.user_id(), is_admin)
            .await?;
        let items = watches
            .into_iter()
            .map(|watch| WantedItem {
                musicbrainz_id: watch.key,
                artist_name: watch.artist_name,
                album_title: watch.album_title,
                kind: watch.kind,
                state: watch.state,
                check_count: watch.check_count,
                next_check_at: Some(watch.next_check_at),
                new_candidate_count: watch.new_candidate_count,
                last_outcome: watch.last_outcome,
                created_at: watch.created_at,
                artist_mbid: watch.artist_mbid,
                year: watch.year,
                cover_url: watch.cover_url,
                user_id: is_admin.then_some(watch.user_id),
                user_name: if is_admin { watch.user_name } else { None },
            })
            .collect::<Vec<_>>();
        let retrying = self.retrying(principal).await?;
        Ok(WantedResponse {
            count: items.len() as u32,
            items,
            retrying,
        })
    }

    /// Failed or short album asks still inside their auto-retry ladder:
    /// the wanted view's read-only "still hunting" rows. A row
    /// graduates into a real watch the sweep
    /// after its ladder runs out.
    async fn retrying(
        &self,
        principal: &Principal,
    ) -> Result<Vec<WantedRetryingItem>, RequestsError> {
        let is_admin = principal.is_admin();
        let mut due = Vec::new();
        for status in [RequestStatus::Failed, RequestStatus::Incomplete] {
            for record in self.store.with_status(RequestKind::Album, status).await? {
                if !is_admin && !record.has_requester(principal.user_id()) {
                    continue;
                }
                let Some(task_id) = record.task_id.clone() else {
                    continue;
                };
                let schedule = match self.dispatch.retry_schedule(&task_id).await {
                    Ok(Some(schedule)) => schedule,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(task_id, ?error, "retry schedule read failed; row skipped");
                        continue;
                    }
                };
                due.push((record, task_id, schedule));
            }
        }
        // The retry pass skips an ask with a held copy (`ask_holds`); the
        // rows say so instead of showing a time that won't come. Only the
        // entry's owner and admins may open it; a co-requester just sees
        // that the owner's held copy waits.
        let ids: Vec<String> = due.iter().map(|(_, task_id, _)| task_id.clone()).collect();
        let tasks = self
            .dispatch
            .tasks_by_ids(&ids)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(?error, "held read failed; retry times shown");
                std::collections::HashMap::new()
            });
        let mut out: Vec<WantedRetryingItem> = due
            .into_iter()
            .map(|(record, task_id, schedule)| {
                let held = tasks.get(&task_id).and_then(|task| task.held.as_ref());
                let waiting_on_held = held.is_some();
                let held_entry_id = held
                    .filter(|entry| {
                        is_admin || entry.owner_user_id.as_deref() == Some(principal.user_id())
                    })
                    .map(|entry| entry.entry_id);
                WantedRetryingItem {
                    musicbrainz_id: record.key.clone(),
                    artist_name: record.artist_name.clone(),
                    album_title: record.album_title.clone(),
                    retry_count: schedule.retry_count,
                    max_attempts: schedule.max_attempts,
                    next_retry_at: (!waiting_on_held).then_some(schedule.next_retry_at),
                    waiting_on_held,
                    held_entry_id,
                    artist_mbid: record.artist_mbid.clone(),
                    year: record.year,
                    cover_url: None,
                    user_id: if is_admin {
                        record.user_id.clone()
                    } else {
                        None
                    },
                    user_name: if is_admin {
                        record.requested_by_name.clone()
                    } else {
                        None
                    },
                }
            })
            .collect();
        out.sort_by_key(|item| (item.waiting_on_held, item.next_retry_at));
        Ok(out)
    }

    /// Stop one wanted watch.
    pub async fn wanted_stop(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<WantedActionResponse, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let change = self
            .wanted
            .stop(&mbid, principal.user_id(), principal.is_admin())
            .await?;
        watch_action(change)
    }

    /// Resume one wanted watch (doubles as "check now" on a watching row).
    pub async fn wanted_resume(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<WantedActionResponse, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let change = self
            .wanted
            .resume(
                &mbid,
                principal.user_id(),
                principal.is_admin(),
                self.now_epoch(),
            )
            .await?;
        watch_action(change)
    }

    /// Clear one watch's unseen candidates.
    pub async fn wanted_seen(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<WantedActionResponse, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let change = self
            .wanted
            .mark_seen(&mbid, principal.user_id(), principal.is_admin())
            .await?;
        watch_action(change)
    }

    /// Remove one wanted watch in any state, and what it has seen.
    pub async fn wanted_remove(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<WantedRemovalResponse, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        if !self
            .wanted
            .remove(&mbid, principal.user_id(), principal.is_admin())
            .await?
        {
            return Err(RequestsError::NotFound);
        }
        Ok(WantedRemovalResponse { removed: 1 })
    }

    /// Remove every stopped or fulfilled watch the caller can see.
    pub async fn wanted_clear_finished(
        &self,
        principal: &Principal,
    ) -> Result<WantedRemovalResponse, RequestsError> {
        let removed = self
            .wanted
            .clear_finished(principal.user_id(), principal.is_admin())
            .await?;
        Ok(WantedRemovalResponse { removed })
    }

    /// Rows plus their linked tasks' progress, in order. Linked tasks are read
    /// in one batch; on a non-busy batch failure, unique ids are read one by
    /// one so a single bad row only blanks itself, stopping early if the
    /// database turns busy. A busy batch read skips progress without retrying
    /// per row. Each owner's quota is read once for the page.
    async fn to_items(&self, records: &[RequestRecord]) -> Vec<RequestItem> {
        let mut reasons = HashMap::new();
        let mut items = Vec::with_capacity(records.len());
        let mut ids: Vec<_> = records
            .iter()
            .filter_map(|row| row.task_id.clone())
            .collect();
        let tasks = match self.dispatch.tasks_by_ids(&ids).await {
            Ok(tasks) => tasks,
            Err(error @ DispatchError::Busy { .. }) => {
                tracing::warn!(
                    ?error,
                    "request task batch read hit busy database; skipping progress"
                );
                HashMap::new()
            }
            Err(error @ DispatchError::Failed(_)) => {
                tracing::warn!(
                    ?error,
                    "reading request tasks individually after batch failure"
                );
                ids.sort_unstable();
                ids.dedup();
                let mut tasks = HashMap::new();
                for id in ids {
                    match self.dispatch.task(&id).await {
                        Ok(Some(task)) => {
                            tasks.insert(id, task);
                        }
                        Ok(None) => {}
                        Err(error @ DispatchError::Busy { .. }) => {
                            tracing::warn!(
                                task_id = %id,
                                ?error,
                                "database busy; stopping per-row task progress fallback"
                            );
                            break;
                        }
                        Err(error @ DispatchError::Failed(_)) => {
                            tracing::warn!(task_id = %id, ?error, "task progress read failed");
                        }
                    }
                }
                tasks
            }
        };
        for record in records {
            let task = record.task_id.as_ref().and_then(|id| tasks.get(id));
            items.push(self.to_item(record, task, &mut reasons).await);
        }
        items
    }

    /// Why a row with no task still waits to start, read from its owner's
    /// quota now; `reasons` keeps each owner's answer for the page. A row
    /// nothing holds back waits on the next pass of waiting requests. A
    /// read failure only loses the reason.
    async fn waiting_reason(
        &self,
        record: &RequestRecord,
        reasons: &mut HashMap<String, Option<WaitingReason>>,
    ) -> Option<WaitingReason> {
        let owner = record.user_id.as_deref()?;
        if let Some(reason) = reasons.get(owner) {
            return *reason;
        }
        let reason = match self.store.account_of(owner).await {
            Ok(Some(principal)) => self
                .waiting_reason_for(&principal, self.now_epoch())
                .await
                .map(|reason| reason.or(Some(WaitingReason::WaitingToStart))),
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        };
        let reason = reason.unwrap_or_else(|error| {
            tracing::warn!(key = %record.key, ?error, "waiting reason unreadable");
            None
        });
        reasons.insert(owner.to_owned(), reason);
        reason
    }

    /// One row plus its pre-read task progress snapshot. Rows without a task
    /// (waiting for approval) or without a loaded snapshot leave the progress
    /// fields empty.
    async fn to_item(
        &self,
        record: &RequestRecord,
        task: Option<&TaskView>,
        reasons: &mut HashMap<String, Option<WaitingReason>>,
    ) -> RequestItem {
        let mut item = RequestItem::from(record);
        if record.is_scheduled() {
            item.waiting_reason = Some(WaitingReason::ScheduledForRelease);
        } else if record.waits_for_quota() {
            item.waiting_reason = self.waiting_reason(record, reasons).await;
        } else if record.status == RequestStatus::Pending
            && record.task_id.is_none()
            && record.dispatch_authorized
        {
            // Its download is being queued, or a busy database stopped it.
            item.waiting_reason = Some(WaitingReason::WaitingToStart);
        }
        let Some(task_id) = record.task_id.as_deref() else {
            return item;
        };
        if let Some(snapshot) = task {
            item.task_state = RequestTaskState::of(snapshot);
            match record.status {
                RequestStatus::Imported => {
                    item.progress = Some(100.0);
                    item.size = snapshot.total_size_bytes.map(|total| total as f64);
                    item.size_remaining = snapshot.total_size_bytes.map(|_| 0.0);
                    item.error_message = None;
                }
                RequestStatus::Pending
                | RequestStatus::Queued
                | RequestStatus::Downloading
                | RequestStatus::AwaitingApproval
                | RequestStatus::Cancelling => {
                    item.progress = Some(snapshot.progress_percent as f64);
                    item.size = snapshot.total_size_bytes.map(|total| total as f64);
                    item.size_remaining = snapshot
                        .total_size_bytes
                        .map(|total| (total - snapshot.downloaded_bytes).max(0) as f64);
                    item.error_message = None;
                }
                RequestStatus::Failed
                | RequestStatus::Incomplete
                | RequestStatus::Rejected
                | RequestStatus::Cancelled => {
                    item.progress = Some(snapshot.progress_percent as f64);
                    item.size = snapshot.total_size_bytes.map(|total| total as f64);
                    item.size_remaining = snapshot
                        .total_size_bytes
                        .map(|total| (total - snapshot.downloaded_bytes).max(0) as f64);
                    item.error_message.clone_from(&snapshot.error_message);
                }
            }
            if snapshot.status == TaskStatus::Queued {
                if !self.readiness.sources.settings_readable() {
                    item.waiting_reason = Some(WaitingReason::SettingsUnreadable);
                } else if !self.readiness.sources.can_acquire() {
                    item.waiting_reason = Some(WaitingReason::NoDownloadSource);
                }
            }
            item.quality.clone_from(&snapshot.quality);
            item.protocol = Some(snapshot.protocol.clone());
        }
        // Only failed rows offer the admin reimport, and
        // only when the task still has its candidate linked.
        if record.status == RequestStatus::Failed {
            match self.dispatch.reimportable(task_id).await {
                Ok(reimportable) => item.can_reimport = Some(reimportable),
                Err(error) => tracing::warn!(task_id, ?error, "reimport check failed"),
            }
            if record.kind == RequestKind::Track {
                match self.dispatch.album_version_only(task_id).await {
                    Ok(found) => item.album_version_only = Some(found),
                    Err(error) => tracing::warn!(task_id, ?error, "hold reason read failed"),
                }
            }
        }
        item
    }
}
