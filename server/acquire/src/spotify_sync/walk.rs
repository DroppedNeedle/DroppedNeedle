//! The walk: a synced playlist's songs the library lacks, requested by
//! themselves under the owner's grant, a few a pass.
//!
//! It visits the songs the sync has not followed up, in playlist order,
//! whose next look for an album is due. A song the library holds (a file,
//! a source, or a track with its ISRC or recording) is followed up with
//! nothing asked. A song gets its album only by proof, through the cached
//! [`AlbumResolver`]; an album the playlist already placed for another of
//! its Spotify album's songs is reused. A song nothing proves waits and is
//! looked for again 1, 3, 7, 14 and 30 days after each look, then every 30
//! days; it is never asked for by name. A song whose album or recording was
//! asked for before, however that request ended, is followed up and not
//! asked again: the sync keeps its own record of what it followed up, so a
//! rejected request the ledger later prunes is never filed again.
//! The one exception is a song its album covered when the library then
//! holds that album without it (another edition, or a one-song album an
//! earlier request left): it is asked for by itself, once.
//!
//! A pass files requests covering at most [`PASS_SONGS`] songs (an album
//! request counts every open song of that album on the list), looks at
//! most [`PASS_LOOKS`] albums up and reads MusicBrainz to file at most
//! [`PASS_CHECKS`] songs; a song whose album was asked for before is
//! followed up from the database alone. Albums are looked for whether or
//! not the owner holds the grant; without it nothing is filed and no
//! proven album moves. A full quota or storage ends the walk and is kept as the sync's
//! hold; the song waits for the next pass. A request refused for a reason
//! that would hold next time has the song looked at again on the look
//! schedule.

use std::collections::HashSet;
use std::time::Duration;

use droppedneedle_auth::Principal;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::collections::db::StoreError;
use droppedneedle_catalog::collections::models::{AlbumPick, FiledKind};
use droppedneedle_catalog::collections::store::playlists::OpenSourceSong;
use droppedneedle_catalog::local::stores::StoreError as LibraryStoreError;
use droppedneedle_kernel::jobs::queue::JobCtx;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::{ProviderError, RequestPriority};

use super::models::SyncHold;
use super::{SpotifySync, stop_of_db};
use crate::imports::spotify_albums::{
    GroupKind, SpotifyAlbum, filed_as_compilation, filed_as_single,
};
use crate::requests::error::RequestsError;
use crate::requests::ledger::RequestStatus;
use crate::requests::models::{AlbumIntake, RequestKind, TrackAsk, TrackIntake};
use crate::requests::service::RequestsService;

/// Songs one pass files requests for, at most.
pub const PASS_SONGS: usize = 25;
/// Albums one pass looks up, at most.
pub const PASS_LOOKS: usize = 25;
/// Songs one pass reads MusicBrainz for to file them, at most: the
/// compilation rule's ISRC read and the song's recording.
pub const PASS_CHECKS: usize = 25;
/// Entries one pass places on albums from cached proofs, overrides or placed
/// albums, at most: keeps a large ungranted playlist to bounded foreground
/// writes.
pub const PASS_PLACEMENTS: usize = 250;
/// Songs whose library copies are checked in one read.
const OWNED_CHUNK: usize = 50;
/// Days after each look before the next: 1, 3, 7, 14, 30, then every 30.
const LOOK_DAYS: [u64; 5] = [1, 3, 7, 14, 30];

/// What a walk did.
#[derive(Debug, Default)]
pub(super) struct Walked {
    /// Songs requested, counting each song an album request carries.
    pub requested: usize,
    /// Why requests wait, when the walk stopped on a full quota or storage.
    pub hold: Option<SyncHold>,
}

/// Why a walk stopped before it was done.
pub(super) enum WalkStop {
    /// The database was busy: the pass goes back.
    Busy,
    /// A store failed; the cause is for the log only.
    Failed(String),
}

impl From<StoreError> for WalkStop {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy(_) => Self::Busy,
            StoreError::Internal(cause) => Self::Failed(cause),
        }
    }
}

/// When the next look for an album is due, after `looks` looks so far
/// (counting the one just made), from `now` (unix ms).
pub(super) fn next_look(now: i64, looks: i64) -> i64 {
    let at = usize::try_from(looks.max(1) - 1).unwrap_or(usize::MAX);
    let days = LOOK_DAYS.get(at).copied().unwrap_or(30);
    let wait = Duration::from_secs(days * 24 * 3600);
    now.saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX))
}

/// The release group a song is on, when it has a valid one.
fn group_of(song: &OpenSourceSong) -> Option<String> {
    song.album_id
        .as_deref()
        .map(|group| group.trim().to_ascii_lowercase())
        .filter(|group| is_valid_mbid(group))
}

/// Whether the library holds `song`: it plays, or a library track carries
/// its ISRC or recording (`owned`, from [`SpotifySync::owned_songs`]).
fn held(song: &OpenSourceSong, owned: &HashSet<String>) -> bool {
    song.playable
        || song.isrc.as_ref().is_some_and(|isrc| owned.contains(isrc))
        || song
            .recording_mbid
            .as_ref()
            .is_some_and(|id| owned.contains(&id.to_ascii_lowercase()))
}

/// Spotify's filing of `song`'s album, as the compilation rule reads it.
fn spotify_filing(song: &OpenSourceSong) -> SpotifyAlbum {
    SpotifyAlbum {
        title: song.album.title.clone(),
        artist: song.album.artist.clone(),
        kind: song.album.kind.map(|kind| kind.as_str().to_owned()),
        total_tracks: song.album.tracks,
        songs: Default::default(),
        isrcs: Default::default(),
    }
}

/// Whether a song on `kind` is asked for as its whole album: moved songs
/// and plain studio albums are, compilations are not, and any other group
/// follows Spotify's filing.
fn whole_album(kind: GroupKind, song: &OpenSourceSong, moved: bool) -> bool {
    moved
        || match kind {
            GroupKind::Studio => true,
            GroupKind::Compilation => false,
            GroupKind::Other => !filed_as_compilation(&spotify_filing(song)),
        }
}

/// Why a database read stopped the walk.
fn stop_of(error: RequestsError) -> WalkStop {
    match error {
        RequestsError::Busy { .. } => WalkStop::Busy,
        error => WalkStop::Failed(format!("{error:?}")),
    }
}

/// The first credited artist of an entry's artist text, as a request
/// names it.
use droppedneedle_kernel::text::first_artist;

impl SpotifySync {
    /// Whether the owner's songs are requested by themselves: by role for
    /// an admin or a trusted user, else by an approved grant. A plain
    /// user's sync with no grant at all (a trusted user since demoted)
    /// asks an admin for one.
    pub(super) async fn holds_grant(
        &self,
        playlist_id: &str,
        role: Role,
        grant: Option<crate::requests::ledger::ApprovalState>,
    ) -> bool {
        use crate::requests::ledger::ApprovalState;
        if role.is_curator() {
            return true;
        }
        if grant.is_none() {
            match self.store.ask_grant_if_none(playlist_id).await {
                Ok(()) => self.events.approvals_changed(),
                Err(error) => tracing::warn!(%error, "spotify sync grant ask not filed"),
            }
        }
        grant == Some(ApprovalState::Approved)
    }

    /// Give the playlist's open songs their albums, and while the owner
    /// holds the grant (`granted`) request them for `owner`, as the sync
    /// row says (`whole_albums`).
    pub(super) async fn walk(
        &self,
        job: &JobCtx,
        playlist_id: &str,
        owner: &Principal,
        whole_albums: bool,
        granted: bool,
    ) -> Result<Walked, WalkStop> {
        let now = self.store.now_ms();
        // Without the grant only a look for an album is due, so only songs
        // with none are read.
        let open = self
            .playlists
            .open_source_songs(playlist_id, now, !granted)
            .await?;
        let mut walked = Walked::default();
        if open.is_empty() {
            if granted {
                self.follow_landed(job, playlist_id, owner, now, 0, &mut walked)
                    .await?;
            }
            return Ok(walked);
        }
        let mut placed = self.playlists.placed_albums(playlist_id).await?;
        placed.retain(|_, group| is_valid_mbid(group));
        let mut seen_albums = HashSet::new();
        let mut album_ids: Vec<String> = Vec::new();
        for song in &open {
            let Some(source_id) = song.album.source_id.as_deref() else {
                continue;
            };
            if source_id.is_empty() || !seen_albums.insert(source_id.to_owned()) {
                continue;
            }
            album_ids.push(source_id.to_owned());
        }
        let overrides = self
            .overrides
            .get_many(owner.user_id(), &album_ids)
            .await
            .map_err(stop_of_db)?;
        let mut unplaced_ids = Vec::new();
        let mut seen_unplaced = HashSet::new();
        for song in &open {
            if group_of(song).is_some() {
                continue;
            }
            let Some(source_id) = song.album.source_id.as_deref() else {
                continue;
            };
            if placed.contains_key(source_id) || overrides.contains_key(source_id) {
                continue;
            }
            if seen_unplaced.insert(source_id.to_owned()) {
                unplaced_ids.push(source_id.to_owned());
            }
        }
        let known = self.resolver.known_groups(&unplaced_ids).await;
        for (id, group) in known {
            if is_valid_mbid(&group) {
                placed.insert(id, group.to_ascii_lowercase());
            }
        }
        let mut prefetch_ids: Vec<String> = Vec::new();
        for song in &open {
            if group_of(song).is_some() {
                continue;
            }
            let Some(source_id) = song.album.source_id.as_deref() else {
                continue;
            };
            if placed.contains_key(source_id)
                || overrides.contains_key(source_id)
                || prefetch_ids.iter().any(|id| id == source_id)
            {
                continue;
            }
            prefetch_ids.push(source_id.to_owned());
            if prefetch_ids.len() >= PASS_LOOKS {
                break;
            }
        }
        let mut musicbrainz_down = false;
        if !prefetch_ids.is_empty() {
            match self
                .resolver
                .spotify_album_urls(&prefetch_ids, RequestPriority::BackgroundSync, job.token())
                .await
            {
                Ok(Some(proven)) => {
                    for (id, group) in proven {
                        if is_valid_mbid(&group) {
                            placed.insert(id, group.to_ascii_lowercase());
                        }
                    }
                }
                Ok(None) => return Ok(walked),
                Err(error) => {
                    tracing::warn!(%error, "spotify sync album url prefetch failed");
                    musicbrainz_down = true;
                }
            }
        }
        let mut followed: HashSet<String> = HashSet::new();
        let (mut looks, mut checks, mut placements) = (0, 0, 0);
        for chunk in open.chunks(OWNED_CHUNK) {
            // What the library holds matters only to songs that may be
            // requested now.
            let owned = if granted {
                self.owned_songs(chunk).await?
            } else {
                HashSet::new()
            };
            // Songs done with this chunk, kept before the next one starts.
            let mut done: Vec<String> = Vec::new();
            let mut stop = false;
            for song in chunk {
                let mut owned_song = song.clone();
                let song = &mut owned_song;
                // Every song left needs a look or a check this pass can no
                // longer make, or waits for the next pass.
                let spent = (looks >= PASS_LOOKS && (!granted || checks >= PASS_CHECKS))
                    || placements >= PASS_PLACEMENTS;
                if walked.requested >= PASS_SONGS || spent || job.token().is_cancelled() {
                    stop = true;
                    break;
                }
                if followed.contains(&song.song_id) {
                    continue;
                }
                if held(song, &owned) {
                    // Followed up under the grant; without it nothing is
                    // looked for either.
                    if granted {
                        followed.insert(song.song_id.clone());
                        done.push(song.song_id.clone());
                    }
                    continue;
                }
                // A song moved onto its own album in this pass is asked for
                // under that album's title, not the one it was read with.
                let mut album_name = song.album_name.clone();
                let override_album = song
                    .album
                    .source_id
                    .as_deref()
                    .and_then(|id| overrides.get(id));
                let (group, moved_to_own) = match group_of(song) {
                    Some(group) => (group, false),
                    None if override_album.is_some() => {
                        let Some(override_album) = override_album else {
                            continue;
                        };
                        let group = override_album.release_group_mbid.to_ascii_lowercase();
                        if !is_valid_mbid(&group) {
                            continue;
                        }
                        if !override_album.album_title.trim().is_empty() {
                            album_name = override_album.album_title.clone();
                        }
                        self.playlists
                            .set_entries_manual_album(
                                playlist_id,
                                &group,
                                &album_name,
                                vec![song.entry_id.clone()],
                                vec![song.song_id.clone()],
                            )
                            .await?;
                        placements += 1;
                        song.pick = Some(AlbumPick::Manual);
                        song.album_id = Some(group.clone());
                        (group, false)
                    }
                    None => {
                        // Placed, URL-proven and freshly cached known groups
                        // are reused even when MusicBrainz is down.
                        let reused = song
                            .album
                            .source_id
                            .as_ref()
                            .and_then(|id| placed.get(id))
                            .cloned();
                        let found = match reused {
                            Some(group) => Some(group),
                            None if musicbrainz_down || looks >= PASS_LOOKS => continue,
                            None => {
                                looks += 1;
                                match self.look(playlist_id, song).await? {
                                    Look::Found(group, _) => Some(group),
                                    Look::Nothing => None,
                                    Look::Down => {
                                        musicbrainz_down = true;
                                        continue;
                                    }
                                }
                            }
                        };
                        match found {
                            Some(group) => {
                                if let Some(source) = &song.album.source_id {
                                    placed.insert(source.clone(), group.clone());
                                }
                                self.playlists
                                    .set_entries_album(
                                        playlist_id,
                                        &group,
                                        vec![(song.entry_id.clone(), None)],
                                    )
                                    .await?;
                                placements += 1;
                                (group, false)
                            }
                            // Kept out of `placed`: the compilation's other
                            // songs are other artists'.
                            None => match self.own_album_unproven(playlist_id, song).await? {
                                Look::Found(group, title) => {
                                    album_name = title.unwrap_or(album_name);
                                    (group, true)
                                }
                                Look::Down => {
                                    musicbrainz_down = true;
                                    continue;
                                }
                                Look::Nothing => {
                                    self.playlists
                                        .look_again(
                                            playlist_id,
                                            &song.song_id,
                                            next_look(now, song.looks + 1),
                                        )
                                        .await?;
                                    continue;
                                }
                            },
                        }
                    }
                };
                if !granted {
                    continue;
                }
                // Asked for before under a key MusicBrainz cannot change:
                // followed up with nothing asked of it.
                if self
                    .covered_before(song, &group, whole_albums, moved_to_own)
                    .await
                    .map_err(stop_of)?
                {
                    followed.insert(song.song_id.clone());
                    done.push(song.song_id.clone());
                    continue;
                }
                if checks >= PASS_CHECKS
                    || (musicbrainz_down
                        && !moved_to_own
                        && song.isrc.is_some()
                        && song.pick.is_none())
                {
                    continue;
                }
                checks += 1;
                let mut moved = moved_to_own || song.pick == Some(AlbumPick::OwnAlbum);
                let group = if moved_to_own {
                    group
                } else {
                    match self.own_album(playlist_id, song, group).await? {
                        Owned::Group(group) => group,
                        Owned::Moved(group, title) => {
                            album_name = title;
                            moved = true;
                            group
                        }
                        Owned::Down => {
                            musicbrainz_down = true;
                            continue;
                        }
                        Owned::Unreadable => {
                            self.playlists
                                .look_again(
                                    playlist_id,
                                    &song.song_id,
                                    next_look(now, song.looks + 1),
                                )
                                .await?;
                            continue;
                        }
                    }
                };
                // A song left on a compilation is asked for by itself: no
                // source holds a 40-track sampler whole, so it would wait.
                // Moved songs and MusicBrainz-proven studio albums still
                // ask for their album whole.
                let manual = song.pick == Some(AlbumPick::Manual);
                let whole = if !whole_albums {
                    false
                } else if moved {
                    true
                } else if manual {
                    whole_album(GroupKind::Other, song, false)
                } else if musicbrainz_down {
                    match self.resolver.cached_group_kind(&group).await {
                        Some(kind) => whole_album(kind, song, false),
                        None => continue,
                    }
                } else {
                    match self.resolver.group_kind(&group).await {
                        Ok(kind) => whole_album(kind, song, false),
                        Err(error)
                            if error.is_retriable()
                                || matches!(error, ProviderError::NotConfigured { .. }) =>
                        {
                            tracing::warn!(
                                %error,
                                "spotify sync stopped checking compilations this pass"
                            );
                            musicbrainz_down = true;
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                "spotify sync could not check a compilation's song"
                            );
                            self.playlists
                                .look_again(
                                    playlist_id,
                                    &song.song_id,
                                    next_look(now, song.looks + 1),
                                )
                                .await?;
                            continue;
                        }
                    }
                };
                let filed = if whole {
                    self.file_album(owner, &group, &album_name, song).await
                } else {
                    self.file_song(owner, &group, &album_name, song).await
                };
                match filed {
                    Ok(Filed::Before) => {
                        followed.insert(song.song_id.clone());
                        done.push(song.song_id.clone());
                    }
                    Ok(Filed::BeforeTrack(recording)) => {
                        self.playlists
                            .mark_filed(
                                playlist_id,
                                vec![song.song_id.clone()],
                                (FiledKind::Track, &recording),
                                now,
                            )
                            .await?;
                        followed.insert(song.song_id.clone());
                    }
                    Ok(Filed::NoRecording) => {
                        self.playlists
                            .look_again(playlist_id, &song.song_id, next_look(now, song.looks + 1))
                            .await?;
                    }
                    Ok(Filed::Now(kind, key)) => {
                        // The song itself, moved or not, and with whole
                        // albums every other open song on that album.
                        let mut covered = vec![song.song_id.clone()];
                        if whole {
                            covered.extend(
                                open.iter()
                                    .filter(|other| {
                                        other.song_id != song.song_id
                                            && !followed.contains(&other.song_id)
                                    })
                                    .filter(|other| {
                                        group_of(other).as_deref() == Some(group.as_str())
                                            || other
                                                .album
                                                .source_id
                                                .as_ref()
                                                .and_then(|id| placed.get(id))
                                                .is_some_and(|placed| *placed == group)
                                    })
                                    .map(|other| other.song_id.clone()),
                            );
                        }
                        // Kept at once, with what was filed, so a restart never
                        // files these again and a kept album knows what to
                        // take back.
                        self.playlists
                            .mark_filed(playlist_id, covered.clone(), (kind, &key), now)
                            .await?;
                        walked.requested += covered.len();
                        followed.extend(covered);
                    }
                    Err(RequestsError::QuotaExceeded { .. }) => {
                        walked.hold = Some(SyncHold::Quota);
                        stop = true;
                        break;
                    }
                    Err(RequestsError::StorageFull { .. }) => {
                        walked.hold = Some(SyncHold::Storage);
                        stop = true;
                        break;
                    }
                    Err(RequestsError::Busy { .. }) => return Err(WalkStop::Busy),
                    Err(RequestsError::Internal { cause }) => {
                        tracing::warn!(%cause, "spotify sync request not filed; tried next pass");
                    }
                    // Refused for a reason the next pass would meet again.
                    Err(error) => {
                        tracing::warn!(?error, "spotify sync request refused; looked at later");
                        self.playlists
                            .look_again(playlist_id, &song.song_id, next_look(now, song.looks + 1))
                            .await?;
                    }
                }
            }
            self.playlists
                .mark_followed_up(playlist_id, done, now)
                .await?;
            // With MusicBrainz down the rest of the songs wait for the
            // next pass.
            if stop || musicbrainz_down {
                return Ok(walked);
            }
        }
        if granted {
            self.follow_landed(job, playlist_id, owner, now, checks, &mut walked)
                .await?;
        }
        Ok(walked)
    }

    /// Ask by themselves for the songs their album covered that the
    /// library now holds without them: another edition of it, or a
    /// one-song album an earlier request left. Each is filed as a song, so
    /// it is asked for once; one MusicBrainz does not put on that album is
    /// looked at again on the look schedule. Spends what is left of the
    /// pass's budgets, `checks` of its reads already made.
    async fn follow_landed(
        &self,
        job: &JobCtx,
        playlist_id: &str,
        owner: &Principal,
        now: i64,
        mut checks: usize,
        walked: &mut Walked,
    ) -> Result<(), WalkStop> {
        if walked.requested >= PASS_SONGS || checks >= PASS_CHECKS || job.token().is_cancelled() {
            return Ok(());
        }
        let covered = self
            .playlists
            .album_covered_source_songs(playlist_id, now)
            .await?;
        if covered.is_empty() {
            return Ok(());
        }
        let mut seen = HashSet::new();
        let groups: Vec<String> = covered
            .iter()
            .filter_map(group_of)
            .filter(|group| seen.insert(group.clone()))
            .collect();
        if groups.is_empty() {
            return Ok(());
        }
        let landed = match self.library.owned_albums(&groups).await {
            Ok(landed) => landed,
            Err(LibraryStoreError::Busy(_)) => return Err(WalkStop::Busy),
            Err(LibraryStoreError::Internal(cause)) => return Err(WalkStop::Failed(cause)),
        };
        if landed.is_empty() {
            return Ok(());
        }
        // An album asked for again (an upgrade, say) still covers its songs.
        let landed_groups: Vec<String> = landed.iter().cloned().collect();
        let asked = self
            .requests
            .store
            .states_of(RequestKind::Album, &landed_groups)
            .await
            .map_err(stop_of)?;
        let ready_groups: HashSet<String> = landed
            .into_iter()
            .filter(|group| {
                !asked.get(group).is_some_and(|(status, _)| {
                    status.is_active() || *status == RequestStatus::Cancelling
                })
            })
            .collect();
        if ready_groups.is_empty() {
            return Ok(());
        }
        let mut ready: Vec<OpenSourceSong> = covered
            .into_iter()
            .filter(|song| group_of(song).is_some_and(|group| ready_groups.contains(&group)))
            .collect();
        if ready.is_empty() {
            return Ok(());
        }
        // Link freshly landed library copies before asking for missing songs by
        // themselves so a landed track on a held album is never asked twice.
        match self
            .playlists
            .owned_by(owner.user_id())
            .link_library_copies(playlist_id)
            .await
        {
            Ok(0) => {}
            Ok(_) => {
                ready = self
                    .playlists
                    .album_covered_source_songs(playlist_id, now)
                    .await?
                    .into_iter()
                    .filter(|song| {
                        group_of(song).is_some_and(|group| ready_groups.contains(&group))
                    })
                    .collect();
                if ready.is_empty() {
                    return Ok(());
                }
            }
            Err(error) => {
                tracing::warn!(%error, "synced songs not linked to the library");
            }
        }
        let mut stop = false;
        for chunk in ready.chunks(OWNED_CHUNK) {
            if walked.requested >= PASS_SONGS || checks >= PASS_CHECKS || job.token().is_cancelled()
            {
                break;
            }
            let owned = self.owned_songs(chunk).await?;
            for song in chunk {
                if walked.requested >= PASS_SONGS
                    || checks >= PASS_CHECKS
                    || job.token().is_cancelled()
                {
                    stop = true;
                    break;
                }
                let Some(group) = group_of(song) else {
                    continue;
                };
                if held(song, &owned) {
                    continue;
                }
                checks += 1;
                let look_again = next_look(now, song.looks + 1);
                let Some(recording) = self.recording_of(&group, song).await else {
                    self.playlists
                        .look_again(playlist_id, &song.song_id, look_again)
                        .await?;
                    continue;
                };
                match self
                    .file_recording(owner, &group, &song.album_name, song, &recording)
                    .await
                {
                    Ok(filed) => {
                        // Asked for before or not, a song is filed by itself once.
                        self.playlists
                            .mark_filed(
                                playlist_id,
                                vec![song.song_id.clone()],
                                (FiledKind::Track, &recording),
                                now,
                            )
                            .await?;
                        if matches!(filed, Filed::Now(..)) {
                            walked.requested += 1;
                        }
                    }
                    Err(RequestsError::QuotaExceeded { .. }) => {
                        walked.hold = Some(SyncHold::Quota);
                        stop = true;
                        break;
                    }
                    Err(RequestsError::StorageFull { .. }) => {
                        walked.hold = Some(SyncHold::Storage);
                        stop = true;
                        break;
                    }
                    Err(RequestsError::Busy { .. }) => return Err(WalkStop::Busy),
                    Err(RequestsError::Internal { cause }) => {
                        tracing::warn!(
                            %cause,
                            "spotify sync song on a held album not filed; tried next pass"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(?error, "spotify sync song on a held album not filed");
                        self.playlists
                            .look_again(playlist_id, &song.song_id, look_again)
                            .await?;
                    }
                }
            }
            if stop {
                break;
            }
        }
        Ok(())
    }

    /// Whether `song`, on its album `group`, was asked for before under a
    /// key the compilation rule cannot change: its album was asked for, or,
    /// with whole albums on and the song kept on its album as a whole
    /// album, the library owns that album. Reads only the database and the
    /// cache.
    async fn covered_before(
        &self,
        song: &OpenSourceSong,
        group: &str,
        whole_albums: bool,
        moved_to_own: bool,
    ) -> Result<bool, RequestsError> {
        if self.asked_before(RequestKind::Album, group, song).await? {
            return Ok(true);
        }
        if !whole_albums {
            return Ok(false);
        }
        let moved = moved_to_own || song.pick == Some(AlbumPick::OwnAlbum);
        let whole = if moved {
            true
        } else {
            let Some(kind) = self.resolver.cached_group_kind(group).await else {
                return Ok(false);
            };
            whole_album(kind, song, false)
        };
        let fixed = whole
            && (moved
                || song.pick.is_some()
                || song.isrc.is_none()
                || !filed_as_compilation(&spotify_filing(song)));
        if !fixed {
            return Ok(false);
        }
        let groups = vec![group.to_owned()];
        let owned = self
            .library
            .owned_albums(&groups)
            .await
            .map_err(|error| RequestsError::internal(&error))?;
        Ok(owned.contains(group))
    }

    /// The album to ask for `song` on: the artist's own album when Spotify
    /// files it on a compilation and its ISRC's recording is there
    /// ([`AlbumResolver::own_group`](crate::imports::spotify_albums::AlbumResolver::own_group)),
    /// moved on the entry, else `group`. A song a person kept on Spotify's
    /// album, or one moved before, stays. MusicBrainz out of reach stops
    /// the pass's MusicBrainz reads; an answer for this song alone that
    /// could not be read has it looked at again later.
    async fn own_album(
        &self,
        playlist_id: &str,
        song: &OpenSourceSong,
        group: String,
    ) -> Result<Owned, WalkStop> {
        let Some(isrc) = song.isrc.as_deref().filter(|_| song.pick.is_none()) else {
            return Ok(Owned::Group(group));
        };
        let filing = spotify_filing(song);
        if !filed_as_compilation(&filing) && self.resolver.is_known_studio_group(&group).await {
            return Ok(Owned::Group(group));
        }
        let own = match self.resolver.own_group(&filing, isrc).await {
            Ok(Some(own)) if own.group != group => own,
            Ok(_) => return Ok(Owned::Group(group)),
            Err(error)
                if error.is_retriable() || matches!(error, ProviderError::NotConfigured { .. }) =>
            {
                tracing::warn!(%error, "spotify sync stopped checking compilations this pass");
                return Ok(Owned::Down);
            }
            Err(error) => {
                tracing::warn!(%error, "spotify sync could not check a compilation's song");
                return Ok(Owned::Unreadable);
            }
        };
        let moved = self
            .playlists
            .move_to_own_album(
                playlist_id,
                &song.song_id,
                &song.entry_id,
                (Some(&group), &own.group),
                &own.title,
                own.recording.as_deref(),
            )
            .await?;
        Ok(if moved {
            Owned::Moved(own.group, own.title)
        } else {
            Owned::Group(group)
        })
    }

    /// The artist's own album of a song on a Spotify compilation or single
    /// nothing proves, by the song's ISRC ([`pick_own_group_unproven`]'s rule,
    /// which needs only Spotify's filing), moved onto its entry as the rule
    /// moves a proven compilation's song. Nothing when the rule does not move
    /// it, a person kept it on Spotify's album, or it has no ISRC. 1-2 track
    /// singles (and any single/EP with at most 2 tracks on the playlist) hit
    /// the `isrc_recordings` cache populated by `by_isrc`; 3-6 track unlisted
    /// Spotify `"single"`/EPs with more than 2 playlist tracks do at most
    /// `N - 2` cached ISRC reads, while other albums are left so their songs'
    /// ISRCs do not each cost a search.
    ///
    /// [`pick_own_group_unproven`]: crate::imports::spotify_albums::pick_own_group_unproven
    async fn own_album_unproven(
        &self,
        playlist_id: &str,
        song: &OpenSourceSong,
    ) -> Result<Look, WalkStop> {
        let Some(isrc) = song.isrc.as_deref().filter(|_| song.pick.is_none()) else {
            return Ok(Look::Nothing);
        };
        let filing = spotify_filing(song);
        if !(filed_as_compilation(&filing) || filed_as_single(&filing)) {
            return Ok(Look::Nothing);
        }
        let own = match self.resolver.own_group_unproven(&filing, isrc).await {
            Ok(Some(own)) => own,
            Ok(None) => return Ok(Look::Nothing),
            Err(error)
                if error.is_retriable() || matches!(error, ProviderError::NotConfigured { .. }) =>
            {
                tracing::warn!(%error, "spotify sync stopped checking compilations this pass");
                return Ok(Look::Down);
            }
            Err(error) => {
                tracing::warn!(%error, "spotify sync could not check a compilation's song");
                return Ok(Look::Nothing);
            }
        };
        let moved = self
            .playlists
            .move_to_own_album(
                playlist_id,
                &song.song_id,
                &song.entry_id,
                (None, &own.group),
                &own.title,
                own.recording.as_deref(),
            )
            .await?;
        Ok(if moved {
            Look::Found(own.group, Some(own.title))
        } else {
            Look::Nothing
        })
    }

    /// The ISRCs and recordings among `songs` a library track carries.
    async fn owned_songs(&self, songs: &[OpenSourceSong]) -> Result<HashSet<String>, WalkStop> {
        let isrcs: Vec<String> = songs.iter().filter_map(|song| song.isrc.clone()).collect();
        let recordings: Vec<String> = songs
            .iter()
            .filter_map(|song| song.recording_mbid.as_deref())
            .map(str::to_ascii_lowercase)
            .filter(|id| is_valid_mbid(id))
            .collect();
        match self.library.owned_songs(&isrcs, &recordings).await {
            Ok(owned) => Ok(owned),
            Err(LibraryStoreError::Busy(_)) => Err(WalkStop::Busy),
            Err(LibraryStoreError::Internal(cause)) => Err(WalkStop::Failed(cause)),
        }
    }

    /// Look for the album of `song`, by proof only: the Spotify album
    /// rebuilt from what the playlist kept about its songs on it.
    async fn look(&self, playlist_id: &str, song: &OpenSourceSong) -> Result<Look, WalkStop> {
        let siblings = match &song.album.source_id {
            Some(source) => {
                self.playlists
                    .source_album_songs(playlist_id, source)
                    .await?
            }
            None => vec![(song.track_name.clone(), song.isrc.clone())],
        };
        let mut album = SpotifyAlbum {
            title: song.album.title.clone(),
            artist: if song.album.artist.is_empty() {
                first_artist(&song.artist_name)
            } else {
                song.album.artist.clone()
            },
            kind: song.album.kind.map(|kind| kind.as_str().to_owned()),
            total_tracks: song.album.tracks,
            songs: Default::default(),
            isrcs: Default::default(),
        };
        for (title, isrc) in siblings {
            if !title.trim().is_empty() {
                album.songs.insert(title);
            }
            if let Some(isrc) = isrc {
                album.add_isrc(&isrc);
            }
        }
        Ok(
            match self
                .resolver
                .resolve_for_uncached(
                    song.album.source_id.as_deref(),
                    &album,
                    RequestPriority::BackgroundSync,
                )
                .await
            {
                Ok(Some(group)) => Look::Found(group.to_ascii_lowercase(), None),
                Ok(None) => Look::Nothing,
                Err(error) => {
                    tracing::warn!(%error, "spotify sync stopped looking albums up this pass");
                    Look::Down
                }
            },
        )
    }

    /// Whether `key` was asked for before, however that request ended: the
    /// sync never asks twice. A song a person kept on Spotify's album may be
    /// asked for again where their choice cancelled the sync's request.
    async fn asked_before(
        &self,
        kind: RequestKind,
        key: &str,
        song: &OpenSourceSong,
    ) -> Result<bool, RequestsError> {
        let states = self
            .requests
            .store
            .states_of(kind, std::slice::from_ref(&key.to_owned()))
            .await?;
        let kept = matches!(song.pick, Some(AlbumPick::KeptSpotify | AlbumPick::Manual));
        Ok(states
            .get(key)
            .is_some_and(|(status, _)| !(kept && *status == RequestStatus::Cancelled)))
    }

    /// Ask for the album `group`, titled `album_name`, of `song`, unless it
    /// was asked for before or the library owns it.
    async fn file_album(
        &self,
        owner: &Principal,
        group: &str,
        album_name: &str,
        song: &OpenSourceSong,
    ) -> Result<Filed, RequestsError> {
        if self.asked_before(RequestKind::Album, group, song).await? {
            return Ok(Filed::Before);
        }
        let groups = vec![group.to_owned()];
        let owned = self
            .library
            .owned_albums(&groups)
            .await
            .map_err(|error| RequestsError::internal(&error))?;
        if owned.contains(group) {
            return Ok(Filed::Before);
        }
        let intake = AlbumIntake {
            musicbrainz_id: group.to_owned(),
            artist: Some(first_artist(&song.artist_name)),
            album: Some(album_name.to_owned()).filter(|name| !name.trim().is_empty()),
            year: None,
            artist_mbid: None,
            release_mbid: None,
            monitor_artist: false,
            auto_download_artist: false,
            made_from: None,
            release_date: None,
            search_now: false,
        };
        RequestsService::new(&self.requests)
            .request_album_granted(owner, &intake)
            .await?;
        Ok(Filed::Now(FiledKind::Album, group.to_owned()))
    }

    /// Ask for `song` alone on album `group`, titled `album_name`, unless it
    /// or its album was asked for before.
    async fn file_song(
        &self,
        owner: &Principal,
        group: &str,
        album_name: &str,
        song: &OpenSourceSong,
    ) -> Result<Filed, RequestsError> {
        if self.asked_before(RequestKind::Album, group, song).await? {
            return Ok(Filed::Before);
        }
        let Some(recording) = self.recording_of(group, song).await else {
            return Ok(Filed::NoRecording);
        };
        self.file_recording(owner, group, album_name, song, &recording)
            .await
    }

    /// Ask for `song` alone as `recording` on album `group`, titled
    /// `album_name`, unless it was asked for before or the library holds it.
    async fn file_recording(
        &self,
        owner: &Principal,
        group: &str,
        album_name: &str,
        song: &OpenSourceSong,
        recording: &str,
    ) -> Result<Filed, RequestsError> {
        if self
            .asked_before(RequestKind::Track, recording, song)
            .await?
        {
            return Ok(Filed::BeforeTrack(recording.to_owned()));
        }
        let intake = TrackIntake {
            recording_mbid: recording.to_owned(),
            artist_name: first_artist(&song.artist_name),
            track_title: song.track_name.clone(),
            album_title: Some(album_name.to_owned()).filter(|name| !name.trim().is_empty()),
            duration_seconds: song.duration_ms.map(|ms| (ms + 500) / 1000),
            release_group_mbid: Some(group.to_owned()),
            artist_mbid: None,
            release_mbid: None,
        };
        match RequestsService::new(&self.requests)
            .request_track(owner, &intake, TrackAsk::GrantedImport)
            .await
        {
            Ok(_) => Ok(Filed::Now(FiledKind::Track, recording.to_owned())),
            Err(RequestsError::AlreadyInLibrary) => Ok(Filed::BeforeTrack(recording.to_owned())),
            Err(error) => Err(error),
        }
    }

    /// The song's recording on `group`: the one its ISRC's recordings put
    /// there, else the entry's own, else the one track of its title on the
    /// group's tracklist.
    async fn recording_of(&self, group: &str, song: &OpenSourceSong) -> Option<String> {
        if let Some(isrc) = &song.isrc {
            match self
                .resolver
                .recording_on_group(isrc, group, RequestPriority::BackgroundSync)
                .await
            {
                Ok(Some(recording)) => return Some(recording),
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "spotify sync isrc read failed"),
            }
        }
        if let Some(recording) = song
            .recording_mbid
            .as_deref()
            .map(str::to_ascii_lowercase)
            .filter(|id| is_valid_mbid(id))
        {
            return Some(recording);
        }
        match crate::playlist_requests::recording_on(
            &self.catalog,
            group,
            &song.track_name,
            RequestPriority::BackgroundSync,
        )
        .await
        {
            Ok(recording) => Some(recording),
            Err(error) => {
                tracing::debug!(?error, "spotify sync song not on its album's tracklist");
                None
            }
        }
    }
}

/// The album a song is asked for on, or why it waits.
enum Owned {
    Group(String),
    /// Moved onto the artist's own album: its group and title.
    Moved(String, String),
    /// MusicBrainz is out of reach: no more of its reads this pass.
    Down,
    /// MusicBrainz's answer for this song could not be read.
    Unreadable,
}

/// What a look for an album found.
enum Look {
    /// The album's group, and its title when the song was moved onto the
    /// artist's own album.
    Found(String, Option<String>),
    Nothing,
    Down,
}

/// What filing a song did.
enum Filed {
    /// Its album was asked for before or is held by the library: nothing filed.
    Before,
    /// Its recording was asked for before or is held by the library: nothing
    /// filed, and the song is done at the track level too.
    BeforeTrack(String),
    /// Filed now: an album or a song, by MusicBrainz id.
    Now(FiledKind, String),
    /// No recording to ask for: look again later.
    NoRecording,
}
