//! Playlist creation, import, mutation, membership, cover, and source-sync service rules.

use std::collections::{HashMap, HashSet};

use droppedneedle_auth::users::roles::{Admin, Principal};

use super::super::CollectionsService;
use super::super::favorites::library_error;
use super::{
    COVER_TYPES, MAX_CHECK_TRACKS, MAX_COVER_BYTES, Planned, WEEKLY_MIX_PREFIX, clean_name,
    clean_source, clean_sources, cover_url, import_entry, kept_entry, summary, to_entry,
};
use crate::collections::db::StoreError;
use crate::collections::discover_lists;
use crate::collections::error::CollectionsError;
use crate::collections::import;
use crate::collections::models::{
    AddTracksBody, AddTracksResponse, CheckTracksBody, CheckTracksResponse, CoverUploadBody,
    CreatePlaylistBody, HeldCopy, ImportPlaylistBody, ImportPlaylistResponse,
    ImportUnmatchedReason as Reason, MembersResponse, PlaylistDetail, PlaylistListItem,
    PlaylistSummary, PlaylistTrack, RedactedPlaylist, ResolveSourcesResponse, UpdatePlaylistBody,
    UpdateTrackBody,
};
use crate::collections::store::playlists::{
    CoverImage, EntryNames, NewEntry, SavedPlaylist, Written,
};
use crate::local::player::PlayerTrack;
use crate::local::view::LibraryView;
use crate::metadata::clean_recording;

impl CollectionsService<'_> {
    /// The stub the caller's list shows for a playlist they may not read.
    /// None when the list does not show it as one: readable, unknown, or
    /// private with no owner and the caller is not an admin.
    pub async fn private_stub(
        &self,
        user_id: &str,
        admin: bool,
        playlist_id: &str,
    ) -> Result<Option<RedactedPlaylist>, CollectionsError> {
        let listed = self.list_playlists(user_id, admin).await?;
        Ok(listed.playlists.into_iter().find_map(|item| match item {
            PlaylistListItem::Redacted(stub) if stub.id == playlist_id => Some(stub),
            _ => None,
        }))
    }

    /// Create a playlist owned by the caller; returns its id. A second
    /// import of the same source for the same user is a conflict.
    pub async fn create_named(
        &self,
        user_id: &str,
        name: &str,
        source_ref: Option<&str>,
    ) -> Result<String, CollectionsError> {
        let name = clean_name(name)?;
        self.playlists()
            .owned_by(user_id)
            .create(&name, source_ref)
            .await?
            .ok_or_else(|| CollectionsError::Conflict {
                message: "This playlist was already imported".to_owned(),
            })
    }

    /// Create a playlist owned by the caller holding `entries`, as one
    /// write.
    pub async fn create_with_entries(
        &self,
        user_id: &str,
        name: &str,
        entries: Vec<NewEntry>,
    ) -> Result<SavedPlaylist, CollectionsError> {
        let name = clean_name(name)?;
        let (id, at) = self
            .playlists()
            .owned_by(user_id)
            .create_with(&name, entries)
            .await?;
        Ok(SavedPlaylist {
            id,
            name,
            is_public: false,
            created_at: at,
            updated_at: at,
        })
    }

    /// Import a playlist file into a new private playlist of the caller's.
    /// Matched tracks are inserted in file order; the first occurrence of
    /// a track wins and later ones are reported.
    pub async fn import_playlist_file(
        &self,
        user_id: &str,
        body: &ImportPlaylistBody,
    ) -> Result<ImportPlaylistResponse, CollectionsError> {
        let name = clean_name(&body.name)?;
        if body.content.len() > import::MAX_IMPORT_BYTES {
            return Err(CollectionsError::invalid(
                "Playlist file is larger than 2 MB",
            ));
        }
        let import::Parsed {
            entries,
            over_limit,
        } = import::parse(body.format, &body.content);
        let identities = self
            .state
            .items
            .track_identities()
            .await
            .map_err(library_error)?;
        let index = import::ImportIndex::new(identities);
        let mut planned: Vec<Planned> = Vec::new();
        let mut seen = HashSet::new();
        let mut unmatched = Vec::new();
        for entry in &entries {
            if entry.path.trim().is_empty()
                && entry.title.trim().is_empty()
                && entry.artist.trim().is_empty()
            {
                unmatched.push(import::unmatched(entry, Reason::NamesNothing));
                continue;
            }
            if let Some(id) = index.find(entry) {
                if !seen.insert(id.to_owned()) {
                    unmatched.push(import::unmatched(entry, Reason::Duplicate));
                    continue;
                }
                planned.push(Planned::Matched(entry, id.to_owned()));
                continue;
            }
            // A row that names a title and an artist becomes an entry with
            // no source, so an import can carry songs the library lacks,
            // unless the import asked for library songs only.
            if !body.library_only
                && !entry.title.trim().is_empty()
                && !entry.artist.trim().is_empty()
            {
                planned.push(Planned::Kept(entry));
                continue;
            }
            unmatched.push(import::unmatched(entry, Reason::NoMatch));
        }
        let ids: Vec<String> = planned
            .iter()
            .filter_map(|planned| match planned {
                Planned::Matched(_, id) => Some(id.clone()),
                Planned::Kept(_) => None,
            })
            .collect();
        let tracks = self
            .state
            .items
            .tracks_by_ids(&LibraryView::everything(), &ids)
            .await
            .map_err(library_error)?;
        let by_id: HashMap<String, PlayerTrack> = tracks
            .into_iter()
            .map(|track| (track.id.clone(), track))
            .collect();
        let mut new_entries = Vec::with_capacity(planned.len());
        let mut kept = 0_usize;
        let mut kept_an_album = false;
        for planned in planned {
            match planned {
                Planned::Matched(entry, id) => match by_id.get(&id) {
                    Some(track) => new_entries.push(import_entry(track)),
                    None => unmatched.push(import::unmatched(entry, Reason::NoMatch)),
                },
                Planned::Kept(entry) => {
                    let entry = kept_entry(entry);
                    kept_an_album |= !entry.album_name.is_empty();
                    new_entries.push(entry);
                    kept += 1;
                }
            }
        }
        let matched = new_entries.len() - kept;
        let playlists = self.playlists();
        let owned = playlists.owned_by(user_id);
        // A kept song that names its album is looked up in the background.
        let (playlist_id, _) = if kept_an_album {
            owned
                .create_identifying(&name, new_entries, &self.state.jobs)
                .await?
        } else {
            owned.create_with(&name, new_entries).await?
        };
        Ok(ImportPlaylistResponse {
            playlist_id,
            name,
            matched,
            kept,
            unmatched,
            over_limit,
        })
    }

    /// Rewrite the `served` entries of a playlist (the ones a player app
    /// was shown) as `entries` and, when `name` is given, rename it, as one
    /// write. Entries the app was not shown stay where they are, and a
    /// served entry of a file still listed keeps its id.
    pub async fn rewrite_served(
        &self,
        user_id: &str,
        playlist_id: &str,
        name: Option<&str>,
        served: Vec<String>,
        entries: Vec<NewEntry>,
    ) -> Result<SavedPlaylist, CollectionsError> {
        let name = name.map(clean_name).transpose()?;
        let written = self
            .playlists()
            .owned_by(user_id)
            .rewrite_served_named(
                playlist_id,
                name.as_deref(),
                served.clone(),
                entries.clone(),
            )
            .await?;
        if let Written::Missing = written
            && let Some(row) = self.editor_row(user_id, playlist_id).await?
            && name.as_ref().is_none_or(|name| *name == row.name)
        {
            let written = self
                .playlists()
                .editable_by(user_id)
                .rewrite_served(playlist_id, served, entries)
                .await?;
            self.found_edit(user_id, playlist_id, written).await?;
            let row = self.readable_playlist(user_id, playlist_id).await?;
            return Ok(SavedPlaylist {
                id: row.id,
                name: row.name,
                is_public: row.is_public,
                created_at: row.created_at,
                updated_at: row.updated_at,
            });
        }
        self.found(user_id, playlist_id, written).await
    }

    /// Create a playlist (native body). A provenance only the app's own
    /// lists carry is refused: a person never makes one of those.
    pub async fn create_playlist(
        &self,
        caller: &Principal,
        body: &CreatePlaylistBody,
    ) -> Result<PlaylistDetail, CollectionsError> {
        if body.source_ref.as_deref().is_some_and(|source| {
            discover_lists::is_discover_list(source) || source.starts_with(WEEKLY_MIX_PREFIX)
        }) {
            return Err(CollectionsError::InvalidInput {
                message: "That source is kept for playlists the app makes".to_owned(),
            });
        }
        let id = self
            .create_named(caller.user_id(), &body.name, body.source_ref.as_deref())
            .await?;
        self.get_playlist(caller, &id).await
    }

    /// Rename a playlist. A missing name leaves it unchanged.
    pub async fn update_playlist(
        &self,
        caller: &Principal,
        playlist_id: &str,
        body: &UpdatePlaylistBody,
    ) -> Result<PlaylistDetail, CollectionsError> {
        let user_id = caller.user_id();
        match body.name.as_deref() {
            Some(name) => self.rename(user_id, playlist_id, name).await?,
            None => self.require_owner(user_id, playlist_id).await?,
        }
        self.get_playlist(caller, playlist_id).await
    }

    /// Rename a playlist, reading nothing back.
    pub async fn rename(
        &self,
        user_id: &str,
        playlist_id: &str,
        name: &str,
    ) -> Result<(), CollectionsError> {
        let name = clean_name(name)?;
        let written = self
            .playlists()
            .owned_by(user_id)
            .rename(playlist_id, &name)
            .await?;
        if let Written::Missing = written
            && let Some(row) = self.editor_row(user_id, playlist_id).await?
            && row.name == name
        {
            return Ok(());
        }
        self.found(user_id, playlist_id, written).await
    }

    /// Delete a playlist as the signed-in caller: their own, or as an admin
    /// one with no owner. Every other playlist answers as
    /// [`Self::require_owner`] does. Each write checks who holds the row in
    /// its own statement.
    pub async fn delete_as_caller(
        &self,
        caller: &Principal,
        playlist_id: &str,
    ) -> Result<(), CollectionsError> {
        let user_id = caller.user_id();
        let written = self
            .playlists()
            .owned_by(user_id)
            .delete(playlist_id)
            .await?;
        if matches!(written, Written::Missing)
            && let Ok(admin) = Admin::try_from(caller.clone())
            && matches!(
                self.playlists().strays(&admin).delete(playlist_id).await?,
                Written::Done(())
            )
        {
            return Ok(());
        }
        self.found(user_id, playlist_id, written).await
    }

    /// Delete one of the caller's own playlists.
    pub async fn delete_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<(), CollectionsError> {
        let written = self
            .playlists()
            .owned_by(user_id)
            .delete(playlist_id)
            .await?;
        self.found(user_id, playlist_id, written).await
    }

    /// Flip visibility.
    pub async fn set_visibility(
        &self,
        user_id: &str,
        playlist_id: &str,
        public: bool,
    ) -> Result<PlaylistSummary, CollectionsError> {
        self.set_public(user_id, playlist_id, public).await?;
        let row = self.readable_playlist(user_id, playlist_id).await?;
        Ok(summary(&row, user_id, false, self.state.db.now_ms()))
    }

    /// Flip visibility, reading nothing back.
    pub async fn set_public(
        &self,
        user_id: &str,
        playlist_id: &str,
        public: bool,
    ) -> Result<(), CollectionsError> {
        let written = self
            .playlists()
            .owned_by(user_id)
            .set_public(playlist_id, public)
            .await?;
        if let Written::Missing = written
            && let Some(row) = self.editor_row(user_id, playlist_id).await?
            && row.is_public == public
        {
            return Ok(());
        }
        self.found(user_id, playlist_id, written).await
    }

    /// The people the caller's playlist is shared with.
    pub async fn members(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<MembersResponse, CollectionsError> {
        self.require_owner(user_id, playlist_id).await?;
        let members = self
            .playlists()
            .owned_by(user_id)
            .members(playlist_id)
            .await?;
        Ok(MembersResponse { members })
    }

    /// Share the caller's playlist with exactly `user_ids`, of whom
    /// `editor_ids` may change its songs; empty unshares it. Every id must
    /// name another user, and every editor must be one of them.
    pub async fn set_members(
        &self,
        user_id: &str,
        playlist_id: &str,
        mut user_ids: Vec<String>,
        editor_ids: &[String],
    ) -> Result<MembersResponse, CollectionsError> {
        user_ids.sort();
        user_ids.dedup();
        let unknown = || CollectionsError::invalid("Share only with other users of this server");
        if user_ids.iter().any(|id| id == user_id) {
            return Err(unknown());
        }
        if editor_ids
            .iter()
            .any(|id| user_ids.binary_search(id).is_err())
        {
            return Err(CollectionsError::invalid(
                "Only people it is shared with can edit it",
            ));
        }
        let editors: HashSet<&String> = editor_ids.iter().collect();
        let members = user_ids
            .iter()
            .map(|id| (id.clone(), editors.contains(id)))
            .collect();
        let written = self
            .playlists()
            .owned_by(user_id)
            .set_members(playlist_id, members)
            .await?;
        if !self.found(user_id, playlist_id, written).await? {
            return Err(unknown());
        }
        self.members(user_id, playlist_id).await
    }

    /// Stop seeing a playlist shared with the caller; 404 when it is not
    /// shared with them.
    pub async fn leave(&self, user_id: &str, playlist_id: &str) -> Result<(), CollectionsError> {
        if self
            .playlists()
            .visible_to(user_id)
            .leave(playlist_id)
            .await?
        {
            Ok(())
        } else {
            Err(CollectionsError::NotFound)
        }
    }

    /// Insert ready-made entries at a position (None appends); returns the
    /// new entry ids.
    pub async fn add_entries(
        &self,
        user_id: &str,
        playlist_id: &str,
        position: Option<usize>,
        entries: Vec<NewEntry>,
    ) -> Result<Vec<String>, CollectionsError> {
        let written = self
            .playlists()
            .editable_by(user_id)
            .insert(playlist_id, position, entries)
            .await?;
        self.found_edit(user_id, playlist_id, written).await
    }

    /// Add native tracks at a position, or append.
    pub async fn add_tracks(
        &self,
        user_id: &str,
        playlist_id: &str,
        body: &AddTracksBody,
    ) -> Result<AddTracksResponse, CollectionsError> {
        let entries = body
            .tracks
            .iter()
            .map(to_entry)
            .collect::<Result<Vec<_>, _>>()?;
        let added = self
            .add_entries(user_id, playlist_id, body.position, entries)
            .await?;
        let tracks = self
            .playlists()
            .visible_to(user_id)
            .tracks(playlist_id)
            .await?
            .into_iter()
            .filter(|track| added.contains(&track.id))
            .collect();
        Ok(AddTracksResponse { tracks })
    }

    /// Remove entries by id, skipping unknown ids; returns how many went.
    pub async fn remove_entries(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_ids: &[String],
    ) -> Result<usize, CollectionsError> {
        let written = self
            .playlists()
            .editable_by(user_id)
            .remove(playlist_id, entry_ids)
            .await?;
        self.found_edit(user_id, playlist_id, written).await
    }

    /// Remove one entry; an unknown entry is 404.
    pub async fn remove_entry(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_id: &str,
    ) -> Result<(), CollectionsError> {
        let removed = self
            .remove_entries(user_id, playlist_id, &[entry_id.to_owned()])
            .await?;
        if removed == 0 {
            return Err(CollectionsError::NotFound);
        }
        Ok(())
    }

    /// Move one entry, clamping past-the-end; returns where it landed.
    pub async fn move_entry(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_id: &str,
        position: usize,
    ) -> Result<usize, CollectionsError> {
        let written = self
            .playlists()
            .editable_by(user_id)
            .move_entry(playlist_id, entry_id, position)
            .await?;
        self.found_edit(user_id, playlist_id, written).await
    }

    /// Update one entry's source fields.
    pub async fn update_track(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_id: &str,
        body: &UpdateTrackBody,
    ) -> Result<PlaylistTrack, CollectionsError> {
        let source_type = body.source_type.as_deref().map(clean_source).transpose()?;
        let sources = body
            .available_sources
            .as_deref()
            .map(clean_sources)
            .transpose()?;
        let written = self
            .playlists()
            .editable_by(user_id)
            .update_sources(playlist_id, entry_id, source_type, sources)
            .await?;
        self.found_edit(user_id, playlist_id, written).await?;
        self.playlists()
            .visible_to(user_id)
            .tracks(playlist_id)
            .await?
            .into_iter()
            .find(|track| track.id == entry_id)
            .ok_or(CollectionsError::NotFound)
    }

    /// Which of the caller's readable playlists hold each queried track,
    /// matched on exact name, artist and album. At most
    /// [`MAX_CHECK_TRACKS`] tracks per check.
    pub async fn check_track_membership(
        &self,
        user_id: &str,
        body: &CheckTracksBody,
    ) -> Result<CheckTracksResponse, CollectionsError> {
        if body.tracks.len() > MAX_CHECK_TRACKS {
            return Err(CollectionsError::invalid("At most 1000 tracks per check"));
        }
        let asked = body
            .tracks
            .iter()
            .map(|query| EntryNames {
                track_name: &query.track_name,
                artist_name: &query.artist_name,
                album_name: &query.album_name,
            })
            .collect::<Vec<_>>();
        let copies = body
            .tracks
            .iter()
            .map(|query| match query.local_track_id.as_deref() {
                Some(file) => (Some(file), None),
                None => (
                    None,
                    query.recording_mbid.as_deref().and_then(clean_recording),
                ),
            })
            .collect::<Vec<_>>();
        let mut membership = (0..asked.len())
            .map(|index| (index.to_string(), Vec::new()))
            .collect::<HashMap<_, _>>();
        let (exact, held) = self
            .playlists()
            .visible_to(user_id)
            .holding(&asked, &copies)
            .await?;
        for (index, playlist_id) in exact {
            if let Some(holding) = membership.get_mut(&index.to_string()) {
                holding.push(playlist_id);
            }
        }
        let mut other_copies = HashMap::<String, Vec<HeldCopy>>::new();
        for row in held {
            other_copies
                .entry(row.idx.to_string())
                .or_default()
                .push(HeldCopy {
                    playlist_id: row.playlist_id,
                    album_title: row.album_title,
                });
        }
        Ok(CheckTracksResponse {
            membership,
            other_copies,
        })
    }

    /// Link every playlist's entries to the library copies it now holds,
    /// as opening the playlist does; how many entries were linked.
    pub async fn link_library_everywhere(&self) -> Result<usize, CollectionsError> {
        let mut linked = 0;
        for (owner, playlist_id) in self.playlists().to_link().await? {
            match self
                .playlists()
                .owned_by(&owner)
                .link_library_copies(&playlist_id)
                .await
            {
                Ok(count) => linked += count,
                Err(StoreError::Busy(operation)) => {
                    return Err(CollectionsError::Busy { operation });
                }
                // One playlist failing holds back none of the others.
                Err(error) => tracing::warn!(
                    playlist_id,
                    %error,
                    "could not link a playlist's entries to the library"
                ),
            }
        }
        Ok(linked)
    }

    /// Each entry's known sources. First, on the caller's own playlist, an
    /// entry with no source yet whose album the library owns, or whose
    /// exact recording it holds on proof, is pointed at the library's copy,
    /// so an imported song plays once its album is in.
    pub async fn resolve_sources(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<ResolveSourcesResponse, CollectionsError> {
        // Best effort: the sources read below answer either way, and the
        // next visit links again.
        if let Err(error) = self
            .playlists()
            .owned_by(user_id)
            .link_library_copies(playlist_id)
            .await
        {
            tracing::warn!(%error, "playlist entries not linked to the library");
        }
        let sources = self
            .playlist_entries(user_id, playlist_id)
            .await?
            .into_iter()
            .map(|track| (track.id, track.available_sources.unwrap_or_default()))
            .collect();
        Ok(ResolveSourcesResponse { sources })
    }

    /// Store a cover from base64 bytes; returns its URL.
    pub async fn upload_cover(
        &self,
        user_id: &str,
        playlist_id: &str,
        body: &CoverUploadBody,
    ) -> Result<String, CollectionsError> {
        use base64::Engine as _;
        if !COVER_TYPES.contains(&body.content_type.as_str()) {
            return Err(CollectionsError::invalid(
                "Cover must be png, jpeg, or webp",
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(body.image_base64.trim())
            .map_err(|_| CollectionsError::invalid("Cover is not valid base64"))?;
        if bytes.len() > MAX_COVER_BYTES {
            return Err(CollectionsError::invalid("Cover exceeds the 5 MiB limit"));
        }
        if bytes.is_empty() {
            return Err(CollectionsError::invalid("Cover must not be empty"));
        }
        let cover = CoverImage {
            content_type: body.content_type.clone(),
            bytes,
        };
        let written = self
            .playlists()
            .owned_by(user_id)
            .set_cover(playlist_id, cover)
            .await?;
        self.found(user_id, playlist_id, written).await?;
        Ok(cover_url(playlist_id))
    }

    /// Cover bytes of a readable playlist; no cover is 404.
    pub async fn cover(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<CoverImage, CollectionsError> {
        self.playlists()
            .visible_to(user_id)
            .cover(playlist_id)
            .await?
            .ok_or(CollectionsError::NotFound)
    }

    /// Delete the cover; no cover is 404.
    pub async fn remove_cover(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<(), CollectionsError> {
        let written = self
            .playlists()
            .owned_by(user_id)
            .remove_cover(playlist_id)
            .await?;
        self.found(user_id, playlist_id, written).await
    }

    /// Import a remote playlist into the owner's playlists, keyed by its
    /// provenance (`<source>:<id>`). A remote playlist already imported by
    /// this user is not copied again: the answer names the existing
    /// copy. Returns the local id and whether it already existed.
    pub async fn import_playlist(
        &self,
        owner_id: &str,
        source_ref: &str,
        name: &str,
        entries: Vec<NewEntry>,
    ) -> Result<(String, bool), CollectionsError> {
        let playlists = self.playlists().owned_by(owner_id);
        if let Some(existing) = playlists.find_by_source(source_ref).await? {
            return Ok((existing, true));
        }
        let name = clean_name(name).or_else(|_| clean_name("Imported playlist"))?;
        let Some(id) = playlists.create(&name, Some(source_ref)).await? else {
            // A concurrent import won the race; answer with its copy.
            let existing = playlists
                .find_by_source(source_ref)
                .await?
                .ok_or(CollectionsError::NotFound)?;
            return Ok((existing, true));
        };
        if !entries.is_empty() {
            let written = playlists.songs().insert(&id, None, entries).await?;
            self.found(owner_id, &id, written).await?;
        }
        Ok((id, false))
    }
}
