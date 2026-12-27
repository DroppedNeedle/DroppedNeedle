//! Saved albums: the albums a user saved on Spotify, taken into the
//! library their way (issue #1118).
//!
//! An import reads every saved album and proves each with the same
//! [`AlbumResolver`](super::spotify_albums::AlbumResolver) a playlist
//! import uses, so no album is ever asked for by its name. An album the
//! library has joins the user's library under their approval rule; albums
//! actually in their library (`added`, never `asked` for restricted users)
//! become album favorites in one batch write. Any other proven album is
//! filed in one `BatchSource::Import` request batch under the user's own
//! approval, storage cap, and request quota (1 Approval Card + 1 admin
//! alert for plain users; auto-dispatched for trusted/admin), skipping
//! albums already asked for or rejected. Albums nothing proves are counted
//! and sampled in the result, for a person to look up.
//!
//! It only adds: an album un-saved on Spotify keeps its favorite and its
//! request, and an import run again asks for newly saved albums and
//! favorites the ones that landed or were approved since.

use std::collections::{BTreeSet, HashSet};

use droppedneedle_auth::Principal;
use droppedneedle_catalog::collections::db::StoreError;
use droppedneedle_catalog::collections::store::favorites::FavoriteStore;
use droppedneedle_catalog::local::models::LibraryPlace;

use super::spotify::SavedAlbumMatch;
use crate::dispatch::DispatchOrigin;
use crate::requests::batches::BatchFiling;
use crate::requests::batches::models::{BatchOutcome, BatchSource};
use crate::requests::batches::store::{BatchHead, BatchItem, BatchStore, NewBatch};
use crate::requests::error::RequestsError;
use crate::requests::ledger::{RequestStatus, meaningful_name};
use crate::requests::models::RequestKind;
use crate::requests::service::{RequestsService, add_any_held};
use crate::requests::state::RequestsState;

/// Maximum unproven album names included in the SSE notice payload.
const MAX_NOT_FOUND_SAMPLE: usize = 3;

/// Name shown on the grouped approval card for Spotify saved-album requests.
const SAVED_ALBUMS_BATCH_NAME: &str = "Spotify Saved Albums";

/// What one saved-albums import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedAlbumsTaken {
    /// Albums asked for.
    pub requested: u32,
    /// Albums the library has that became favorites now.
    pub favorited: u32,
    /// Albums in the user's library (already or added now).
    pub in_library: u32,
    /// Held albums waiting for an admin to approve adding to a restricted library.
    pub waiting_approval: u32,
    /// Albums already asked for, or rejected before.
    pub skipped: u32,
    /// Albums left un-asked because the user's request limit is full.
    pub over_quota: u32,
    /// Albums left un-asked because storage is full.
    pub storage_full: u32,
    /// Up to [`MAX_NOT_FOUND_SAMPLE`] `Artist - Album` names of unproven
    /// albums, in Spotify's order.
    pub not_found: Vec<String>,
    /// Total albums nothing proved.
    pub not_found_count: u32,
}

/// Files a saved-albums import's albums as favorites and grouped requests.
pub struct SavedAlbumsFiling {
    requests: RequestsState,
    favorites: FavoriteStore,
}

impl SavedAlbumsFiling {
    /// Filing through `requests` and favorites written to `favorites`.
    pub fn new(requests: RequestsState, favorites: FavoriteStore) -> Self {
        Self {
            requests,
            favorites,
        }
    }

    /// Add the albums the server holds to `owner`'s library, favorite the ones
    /// that are actually in their library (`added`, never `asked`), and file
    /// the rest in one grouped request batch.
    ///
    /// # Errors
    ///
    /// A store read or write failure (preserving [`RequestsError::Busy`]).
    pub async fn take(
        &self,
        owner: &Principal,
        albums: &[SavedAlbumMatch],
    ) -> Result<SavedAlbumsTaken, RequestsError> {
        let mut taken = SavedAlbumsTaken::default();
        let mut seen = BTreeSet::new();
        let mut proven = Vec::new();
        for album in albums {
            match &album.group {
                Some(group) if seen.insert(group.clone()) => proven.push((album, group.clone())),
                Some(_) => {}
                None => {
                    taken.not_found_count = taken.not_found_count.saturating_add(1);
                    if taken.not_found.len() < MAX_NOT_FOUND_SAMPLE {
                        taken
                            .not_found
                            .push(format!("{} - {}", album.artist, album.title));
                    }
                }
            }
        }
        if proven.is_empty() {
            return Ok(taken);
        }
        let groups: Vec<String> = proven.iter().map(|(_, group)| group.clone()).collect();
        let held = add_any_held(&self.requests.library, owner, &groups).await?;
        let mut added_album_ids = Vec::new();
        let mut seen_album_ids = HashSet::new();
        for (album_id, place) in held.values() {
            match place {
                LibraryPlace::Yours => {
                    taken.in_library = taken.in_library.saturating_add(1);
                    if seen_album_ids.insert(album_id.as_str()) {
                        added_album_ids.push(album_id.clone());
                    }
                }
                LibraryPlace::Waiting => {
                    taken.waiting_approval = taken.waiting_approval.saturating_add(1);
                }
                LibraryPlace::OnServer | LibraryPlace::NotHeld => {}
            }
        }
        if taken.waiting_approval > 0 {
            self.requests.events.approvals_changed();
        }
        taken.favorited = count(
            self.favorites
                .favorite_albums(owner.user_id(), &added_album_ids)
                .await
                .map_err(store_failure)?,
        );

        let missing_groups: Vec<String> = proven
            .iter()
            .filter(|(_, group)| !held.contains_key(group))
            .map(|(_, group)| group.clone())
            .collect();
        if missing_groups.is_empty() {
            return Ok(taken);
        }
        let statuses = self
            .requests
            .store
            .states_of(RequestKind::Album, &missing_groups)
            .await?;
        let mut asks = Vec::new();
        for (album, group) in proven {
            if held.contains_key(&group) {
                continue;
            }
            let status = statuses.get(&group).map(|state| state.0);
            if status.is_some_and(|status| {
                status.is_active()
                    || status == RequestStatus::Cancelling
                    || status == RequestStatus::Rejected
            }) {
                taken.skipped = taken.skipped.saturating_add(1);
                continue;
            }
            let (Some(artist), Some(title)) = (
                meaningful_name(Some(&album.artist)),
                meaningful_name(Some(&album.title)),
            ) else {
                taken.skipped = taken.skipped.saturating_add(1);
                continue;
            };
            asks.push((group, artist, title));
        }
        if asks.is_empty() {
            return Ok(taken);
        }

        // Check storage admission before quota truncation so storage-full
        // refusals are reported cleanly rather than as request-quota limits.
        match self
            .requests
            .quota
            .check_storage_admission(owner.user_id(), owner.role(), DispatchOrigin::User)
            .await
        {
            Ok(()) => {}
            Err(RequestsError::StorageFull { .. }) => {
                taken.storage_full = count(asks.len());
                return Ok(taken);
            }
            Err(error) => return Err(error),
        }

        if let Some(room) = self.room(owner).await? {
            let room = usize::try_from(room).unwrap_or(usize::MAX);
            if asks.len() > room {
                taken.over_quota = count(asks.len() - room);
                asks.truncate(room);
            }
        }
        if asks.is_empty() {
            return Ok(taken);
        }

        let batch_id = uuid::Uuid::new_v4().to_string();
        let items: Vec<BatchItem> = asks
            .iter()
            .map(|(group, artist, title)| BatchItem {
                item_key: group.clone(),
                release_group_mbid: group.clone(),
                recording_mbid: None,
                artist_mbid: String::new(),
                album_name: title.clone(),
                artist_name: artist.clone(),
                track_title: None,
                outcome: BatchOutcome::Requested,
                request_status: None,
                song_count: None,
                request_generation: None,
            })
            .collect();
        let head = BatchHead {
            id: batch_id.clone(),
            user_id: owner.user_id().to_owned(),
            name: SAVED_ALBUMS_BATCH_NAME.to_owned(),
            source_section: String::new(),
            created_at: self.requests.library.clock().now_ms(),
            source: BatchSource::Import,
            request_kind: RequestKind::Album,
        };
        let batch = NewBatch {
            head,
            items,
            made_from: None,
        };
        let service = RequestsService::new(&self.requests);
        match service.file_discovery_batch(owner, batch).await {
            Ok(BatchFiling::Filed) => {
                let filed = BatchStore::new(self.requests.library.clone())
                    .items(&batch_id)
                    .await?;
                let requested = filed
                    .iter()
                    .filter(|item| item.outcome == BatchOutcome::Requested)
                    .count();
                taken.requested = count(requested);
                taken.skipped = taken
                    .skipped
                    .saturating_add(count(asks.len().saturating_sub(requested)));
            }
            Ok(BatchFiling::Taken { .. }) => {}
            Err(RequestsError::StorageFull { .. }) => {
                taken.storage_full = taken.storage_full.saturating_add(count(asks.len()));
            }
            Err(RequestsError::QuotaExceeded { .. }) => {
                taken.over_quota = taken.over_quota.saturating_add(count(asks.len()));
            }
            Err(error) => return Err(error),
        }
        Ok(taken)
    }

    /// Remaining request quota for `owner` (`None` when unlimited or curator).
    async fn room(&self, owner: &Principal) -> Result<Option<u32>, RequestsError> {
        if owner.role().is_curator() {
            return Ok(None);
        }
        let quota = &self.requests.quota;
        let limits = quota.effective_quota(owner.user_id())?;
        if limits.request_count == 0 {
            return Ok(None);
        }
        let used = quota
            .count_in_window(
                owner.user_id(),
                limits.request_days,
                self.requests.library.now_epoch(),
            )
            .await?;
        Ok(Some(limits.request_count.saturating_sub(used)))
    }
}

fn store_failure(error: StoreError) -> RequestsError {
    match error {
        StoreError::Busy(operation) => RequestsError::Busy { operation },
        StoreError::Internal(cause) => RequestsError::internal(&cause),
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
