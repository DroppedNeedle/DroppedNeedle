//! Saved albums: the albums a user saved on Spotify, taken into the
//! library their way (issue #1118).
//!
//! An import reads every saved album and proves each with the same
//! [`AlbumResolver`](super::spotify_albums::AlbumResolver) a playlist
//! import uses, so no album is ever asked for by its name. An album the
//! library has joins the user's library, as a Discover batch's albums do,
//! and becomes their album favorite; any other proven album
//! is asked for under the user's own approval and quota, as a playlist's
//! Request missing does, skipping one already asked for or rejected.
//! Albums nothing proves are named in the result, for a person to look up.
//!
//! It only adds: an album un-saved on Spotify keeps its favorite and its
//! request, and an import run again asks for newly saved albums and
//! favorites the ones that landed since.

use std::collections::BTreeSet;

use droppedneedle_auth::Principal;
use droppedneedle_catalog::collections::store::favorites::FavoriteStore;
use droppedneedle_catalog::metadata::library::LocalCatalog;

use super::spotify::SavedAlbumMatch;
use crate::requests::error::RequestsError;
use crate::requests::ledger::RequestStatus;
use crate::requests::models::{AlbumIntake, RequestKind};
use crate::requests::service::{RequestsService, add_any_held};
use crate::requests::state::RequestsState;

/// What one saved-albums import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedAlbumsTaken {
    /// Albums asked for.
    pub requested: u32,
    /// Albums the library has that became favorites now.
    pub favorited: u32,
    /// Albums the library has, favorites before or now.
    pub in_library: u32,
    /// Albums already asked for, or rejected before.
    pub skipped: u32,
    /// Albums left un-asked because the user's quota or storage is full.
    pub over_quota: u32,
    /// `Artist - Album` of each album nothing proves, in Spotify's order.
    pub not_found: Vec<String>,
}

/// Files a saved-albums import's albums as favorites and requests.
pub struct SavedAlbumsFiling {
    requests: RequestsState,
    favorites: FavoriteStore,
    library: LocalCatalog,
}

impl SavedAlbumsFiling {
    /// Filing through `requests`, favorites written to `favorites`, and
    /// what the library holds read from `library`.
    pub fn new(requests: RequestsState, favorites: FavoriteStore, library: LocalCatalog) -> Self {
        Self {
            requests,
            favorites,
            library,
        }
    }

    /// Add the albums the server holds to `owner`'s library and favorite
    /// them; ask for the rest.
    ///
    /// # Errors
    ///
    /// A store read or write failure; asks filed before it stay filed.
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
                None => taken
                    .not_found
                    .push(format!("{} - {}", album.artist, album.title)),
            }
        }
        let groups: Vec<String> = proven.iter().map(|(_, group)| group.clone()).collect();
        let owned = self
            .library
            .owned_albums(&groups)
            .await
            .map_err(|error| RequestsError::internal(&error))?;
        let held: Vec<String> = groups
            .iter()
            .filter(|group| owned.contains(*group))
            .cloned()
            .collect();
        taken.in_library = count(held.len());
        add_any_held(&self.requests.library, owner, &held).await?;
        taken.favorited = count(
            self.favorites
                .favorite_group_copies(owner.user_id(), &held)
                .await
                .map_err(|error| RequestsError::internal(&error))?,
        );
        let statuses = self
            .requests
            .store
            .states_of(RequestKind::Album, &groups)
            .await?;
        let service = RequestsService::new(&self.requests);
        let mut wanted = proven.iter().filter(|(_, group)| !owned.contains(group));
        for (album, group) in wanted.by_ref() {
            let status = statuses.get(group).map(|state| state.0);
            if status.is_some_and(|status| {
                status.is_active()
                    || status == RequestStatus::Cancelling
                    || status == RequestStatus::Rejected
            }) {
                taken.skipped += 1;
                continue;
            }
            let intake = AlbumIntake {
                musicbrainz_id: group.clone(),
                artist: Some(album.artist.clone()).filter(|name| !name.trim().is_empty()),
                album: Some(album.title.clone()).filter(|name| !name.trim().is_empty()),
                year: None,
                artist_mbid: None,
                release_mbid: None,
                monitor_artist: false,
                auto_download_artist: false,
                made_from: None,
            };
            match service.request_album(owner, &intake).await {
                Ok(_) => taken.requested += 1,
                // An album the requests service can't name is left, not the import.
                Err(RequestsError::InvalidInput { .. }) => taken.skipped += 1,
                Err(RequestsError::QuotaExceeded { .. } | RequestsError::StorageFull { .. }) => {
                    taken.over_quota = 1;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        taken.over_quota += count(wanted.count());
        Ok(taken)
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
