//! Unified batch filing for album and track request batches.

use std::collections::HashMap;

use droppedneedle_auth::Principal;

use super::intake::status_for_role;
use super::{RequestsService, fresh_record};
use crate::dispatch::DispatchOrigin;
use crate::requests::auth::auto_approves;
use crate::requests::batches::BatchFiling;
use crate::requests::batches::models::BatchOutcome;
use crate::requests::batches::store::{BatchWrite, NewBatch};
use crate::requests::error::RequestsError;
use crate::requests::ledger::{RequestRecord, meaningful_name};
use crate::requests::models::RequestKind;
use crate::requests::quota::QuotaLedger;

impl RequestsService {
    /// File a discovery or playlist album batch: its albums are asked for under
    /// the rules any album ask follows (quota, storage, approval, the chosen
    /// edition), albums someone already asked for are joined, and the batch is
    /// recorded with what each album came to, all in one write.
    pub(crate) async fn file_discovery_batch(
        &self,
        principal: &Principal,
        batch: NewBatch,
    ) -> Result<BatchFiling, RequestsError> {
        self.file_request_batch(principal, batch, &HashMap::new(), false)
            .await
    }

    /// File an album or track request batch in one write. For track batches,
    /// `release_mbid` is always left unset (the download worker picks an
    /// edition carrying the recording) and `track_durations` supplies optional
    /// track lengths keyed by lowercased recording MBID. When `allow_empty` is
    /// true, the batch head and skipped items are persisted even when zero
    /// items needed a new request so idempotency replay works identically.
    pub(crate) async fn file_request_batch(
        &self,
        principal: &Principal,
        batch: NewBatch,
        track_durations: &HashMap<String, i64>,
        allow_empty: bool,
    ) -> Result<BatchFiling, RequestsError> {
        let (user_id, role) = (principal.user_id(), principal.role());
        let needs_approval = !auto_approves(role);
        let now = self.now_epoch();
        let kind = batch.head.request_kind;
        let live = self.store.active_mbids(kind).await?;
        let mut joins = Vec::new();
        let mut asks = Vec::new();
        for item in &batch.items {
            if item.outcome != BatchOutcome::Requested {
                continue;
            }
            let bare_key = match kind {
                RequestKind::Album => item.release_group_mbid.as_str(),
                RequestKind::Track => match item.recording_mbid.as_deref() {
                    Some(rec) => rec,
                    None => continue,
                },
            };
            if live.contains(bare_key) {
                joins.push(bare_key.to_owned());
            } else {
                asks.push((bare_key.to_owned(), item));
            }
        }
        let gate = if asks.is_empty() {
            None
        } else {
            let gate = self.quota.request_gate(
                user_id,
                role,
                u32::try_from(asks.len()).unwrap_or(u32::MAX),
            )?;
            self.quota
                .check_storage_admission(user_id, role, DispatchOrigin::User)
                .await?;
            gate
        };
        let mut records = Vec::with_capacity(asks.len());
        for (bare_key, item) in asks {
            let artist_mbid = Some(item.artist_mbid.trim().to_owned()).filter(|id| !id.is_empty());
            match kind {
                RequestKind::Album => {
                    let (Some(artist_name), Some(album_title)) = (
                        meaningful_name(Some(&item.artist_name)),
                        meaningful_name(Some(&item.album_name)),
                    ) else {
                        continue;
                    };
                    let release_mbid = self
                        .chosen_manual_release_or_none(&item.release_group_mbid)
                        .await;
                    records.push(RequestRecord {
                        artist_name,
                        album_title,
                        artist_mbid,
                        release_mbid,
                        ..fresh_record(
                            RequestKind::Album,
                            bare_key,
                            principal,
                            DispatchOrigin::User,
                            status_for_role(needs_approval),
                            now,
                        )
                    });
                }
                RequestKind::Track => {
                    let (Some(artist_name), Some(track_title)) = (
                        meaningful_name(Some(&item.artist_name)),
                        meaningful_name(item.track_title.as_deref()),
                    ) else {
                        continue;
                    };
                    let album_title = meaningful_name(Some(&item.album_name))
                        .unwrap_or_else(|| "Single track".to_owned());
                    let duration_seconds = track_durations
                        .get(&bare_key)
                        .copied()
                        .filter(|&seconds| seconds > 0);
                    let track_release_group_mbid =
                        Some(item.release_group_mbid.trim().to_ascii_lowercase())
                            .filter(|id| !id.is_empty());
                    records.push(RequestRecord {
                        artist_name,
                        album_title,
                        artist_mbid,
                        // Single-track requests never pin the library's manual
                        // album edition: the worker resolves an edition that
                        // actually carries this recording.
                        release_mbid: None,
                        track_title: Some(track_title),
                        duration_seconds,
                        track_release_group_mbid,
                        ..fresh_record(
                            RequestKind::Track,
                            bare_key,
                            principal,
                            DispatchOrigin::User,
                            status_for_role(needs_approval),
                            now,
                        )
                    });
                }
            }
        }
        if records.is_empty() && joins.is_empty() && !allow_empty {
            let noun = match kind {
                RequestKind::Album => "albums",
                RequestKind::Track => "songs",
            };
            return Err(RequestsError::InvalidInput {
                message: format!(
                    "None of these {noun} could be requested: each one needs an artist and a title."
                ),
            });
        }
        let asker = (user_id.to_owned(), principal.username_display().to_owned());
        let joined = joins.clone();
        match self
            .store
            .file_batch(records, joins, asker, gate, batch, allow_empty)
            .await?
        {
            BatchWrite::Taken { owner } => Ok(BatchFiling::Taken { owner }),
            BatchWrite::Refused(refusal) => Err(QuotaLedger::refusal(&refusal)),
            BatchWrite::NothingFiled => {
                let noun = match kind {
                    RequestKind::Album => "albums",
                    RequestKind::Track => "songs",
                };
                Err(RequestsError::InvalidInput {
                    message: format!("None of these {noun} could be requested."),
                })
            }
            BatchWrite::Filed { won } => {
                for record in &won {
                    self.announce_created(record);
                }
                if !needs_approval {
                    self.dispatch_created(&won, user_id).await;
                } else if !won.is_empty() {
                    self.events.approvals_changed();
                }
                self.start_joined_keys(principal, kind, &joined).await;
                Ok(BatchFiling::Filed)
            }
        }
    }
}
