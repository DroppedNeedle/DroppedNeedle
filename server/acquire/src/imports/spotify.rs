//! Spotify playlist import: the playlist listing and the
//! populate worker the `spotify:import` job runs.
//!
//! Imported playlists persist through the collections playlist store (see
//! [`super::spotify_store`]).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use super::LIKED_SONGS_REF;
use super::error::ImportsError;
use super::models::{
    SpotifyAuthUrlResponse, SpotifyFollowedArtists, SpotifyLikedSongs, SpotifyPlaylistItem,
    SpotifyPlaylistListResponse, SpotifySavedAlbums, SpotifyScopeAccess,
};
use super::spotify_albums::{AlbumResolver, ISRC_SEARCHES, SpotifyAlbum, clean_isrc};
use super::spotify_client::{
    SpotifyClient, SpotifyError, TokenRefresher, best_image_url, playlist_track_count,
};
use super::spotify_oauth::SpotifyConnection;
use super::spotify_store::{
    AlbumOverride, CollectionsPlaylistBridge, SpotifyAlbumOverrides, SqliteSpotifyLinks,
};
use crate::settings::{ConfigSpotifySettings, settings_failed};
use crate::spotify_sync::store::SyncStore;
use droppedneedle_auth::Principal;
use droppedneedle_catalog::collections::models::{AlbumPick, SourceAlbumKind};
use droppedneedle_catalog::collections::store::playlists::SourceAlbum;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::ConfigError;
use droppedneedle_providers::spotify::models::{EntryTrack, PlaylistInfo};
use droppedneedle_providers::{ProviderError, RequestPriority};

/// One imported track row.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedTrack {
    /// Track title.
    pub track_name: String,
    /// Comma-joined artist names.
    pub artist_name: String,
    /// Album title.
    pub album_name: String,
    /// Resolved MusicBrainz release-group id, else empty.
    pub album_id: String,
    /// Chosen source type; empty until auto-link runs.
    pub source_type: String,
    /// Track number, when Spotify reports one.
    pub track_number: Option<i64>,
    /// Disc number, when Spotify reports one.
    pub disc_number: Option<i64>,
    /// Duration in whole seconds, when Spotify reports one.
    pub duration: Option<i64>,
    /// MB cover URL when resolved, else the Spotify image pick.
    pub cover_url: Option<String>,
    /// Spotify's track id.
    pub song_id: String,
    /// The track's ISRC, uppercased, when Spotify gives a well-formed one.
    pub isrc: Option<String>,
    /// What Spotify says about the track's album.
    pub album: SourceAlbum,
    /// How the album was chosen, when a person matched it by hand.
    pub album_pick: Option<AlbumPick>,
}

impl ImportedTrack {
    /// One Spotify track as a playlist row, with the release group found
    /// for its album when one was.
    pub fn from_spotify(
        track: &EntryTrack,
        group: Option<String>,
        album_pick: Option<AlbumPick>,
    ) -> Self {
        let album = track.album.as_ref();
        let cover_url = match &group {
            Some(group) => Some(format!("/api/v3/covers/release-group/{group}?size=250")),
            None => best_image_url(album.and_then(|album| album.images.as_deref()), 250),
        };
        Self {
            track_name: track.name.clone(),
            artist_name: joined_artists(track),
            album_name: album
                .and_then(|album| album.name.clone())
                .unwrap_or_default(),
            album_id: group.unwrap_or_default(),
            source_type: String::new(),
            track_number: track.track_number,
            disc_number: track.disc_number,
            duration: track.duration_ms.map(|ms| ms / 1000),
            cover_url,
            song_id: track.id.clone().unwrap_or_default(),
            isrc: track
                .external_ids
                .as_ref()
                .and_then(|ids| ids.isrc.as_deref())
                .and_then(clean_isrc),
            album: source_album(track),
            album_pick,
        }
    }
}

/// What Spotify says about a track's album: its id, title, first artist
/// (else the track's), type and track count.
pub fn source_album(track: &EntryTrack) -> SourceAlbum {
    let album = track.album.as_ref();
    SourceAlbum {
        source_id: album
            .and_then(|album| album.id.clone())
            .filter(|id| (1..=64).contains(&id.len())),
        title: album
            .and_then(|album| album.name.clone())
            .unwrap_or_default(),
        artist: album
            .and_then(|album| {
                album
                    .artists
                    .iter()
                    .filter_map(|artist| artist.name.as_deref())
                    .find(|name| !name.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| first_artist(track)),
        kind: album
            .and_then(|album| album.album_type.as_deref())
            .and_then(|kind| SourceAlbumKind::parse(&kind.to_ascii_lowercase())),
        tracks: album
            .and_then(|album| album.total_tracks)
            .filter(|count| *count >= 1),
    }
}

/// What a Spotify import step fails with.
#[derive(Debug)]
pub enum ImportFailure {
    /// The Spotify app settings do not read: the work waits until they are
    /// saved again.
    Settings(ConfigError),
    /// Spotify, the user's link or the store failed.
    Spotify(SpotifyError),
    /// MusicBrainz failed while albums were being proven: the work tries
    /// again later rather than call them unfound.
    MusicBrainz(ProviderError),
}

impl From<SpotifyError> for ImportFailure {
    fn from(error: SpotifyError) -> Self {
        Self::Spotify(error)
    }
}

/// Spotify import service: OAuth helpers, playlist listing, and the
/// populate worker the `spotify:import` job runs.
pub struct SpotifyImportService {
    client: SpotifyClient,
    settings: Arc<ConfigSpotifySettings>,
    connections: Arc<SqliteSpotifyLinks>,
    playlists: Arc<CollectionsPlaylistBridge>,
    resolver: Arc<AlbumResolver>,
    syncs: SyncStore,
    overrides: SpotifyAlbumOverrides,
}

/// One Spotify album's release group, and whether a person matched it by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedAlbum {
    group: String,
    title: Option<String>,
    pick: Option<AlbumPick>,
}

/// Map an override store failure: a busy database stays retryable.
fn override_failure(operation: &str, error: DbError) -> ImportFailure {
    ImportFailure::Spotify(match error {
        DbError::Busy { .. } | DbError::LaneClosed => SpotifyError::Busy,
        other => SpotifyError::Store(format!("spotify album overrides {operation}: {other}")),
    })
}

/// Seed `resolved` with the owner's saved override for a Spotify album.
fn insert_override(
    resolved: &mut HashMap<String, ResolvedAlbum>,
    spotify_album_id: &str,
    album: &AlbumOverride,
) {
    resolved.insert(
        spotify_album_id.to_owned(),
        ResolvedAlbum {
            group: album.release_group_mbid.clone(),
            title: Some(album.album_title.clone()).filter(|title| !title.trim().is_empty()),
            pick: Some(AlbumPick::Manual),
        },
    );
}

/// Cover outcome the populate degrades on, never fails on.
#[derive(Debug, Clone, PartialEq)]
pub enum CoverOutcome {
    /// Stored the fetched bytes.
    Stored,
    /// A cover already existed; kept it.
    KeptExisting,
    /// Unusable or failed; the import is untouched.
    Skipped(String),
}

impl SpotifyImportService {
    /// Wall time in milliseconds, for a job's next try.
    pub fn now_ms(&self) -> i64 {
        self.connections.clock().now_ms()
    }

    /// Wire the service from its parts. `syncs` is read before an import
    /// writes: a synced playlist's songs are the sync's to keep.
    pub fn new(
        client: SpotifyClient,
        settings: Arc<ConfigSpotifySettings>,
        connections: Arc<SqliteSpotifyLinks>,
        playlists: Arc<CollectionsPlaylistBridge>,
        resolver: Arc<AlbumResolver>,
        syncs: SyncStore,
        overrides: SpotifyAlbumOverrides,
    ) -> Self {
        Self {
            client,
            settings,
            connections,
            playlists,
            resolver,
            syncs,
            overrides,
        }
    }

    /// Build the authorize URL for one user and state. Requires the admin
    /// app to be enabled and complete; else a 400.
    pub fn auth_url(
        &self,
        redirect_uri: &str,
        state: &str,
    ) -> Result<SpotifyAuthUrlResponse, ImportsError> {
        let raw = self.settings.get_raw().map_err(settings_failed)?;
        if !raw.enabled || raw.client_id.is_empty() || raw.client_secret.expose().is_empty() {
            return Err(ImportsError::InvalidInput {
                message: "Spotify is not configured by the administrator".to_owned(),
            });
        }
        let auth_url = self
            .client
            .authorize_url(&raw.client_id, redirect_uri, state)
            .ok_or_else(|| ImportsError::internal(&"the spotify accounts address is unusable"))?;
        Ok(SpotifyAuthUrlResponse { auth_url })
    }

    /// Wakes after each saved change to the Spotify app settings.
    pub fn settings_changes(&self) -> tokio::sync::watch::Receiver<i64> {
        self.settings.subscribe()
    }

    /// One user's stored link, or `NotLinked`.
    async fn link(&self, user_id: &str) -> Result<SpotifyConnection, SpotifyError> {
        self.connections
            .get(user_id)
            .await?
            .ok_or(SpotifyError::NotLinked)
    }

    /// Refreshing API access over one user's link for work at `priority`,
    /// or the error the app settings do not read with.
    fn refresher(
        &self,
        user_id: &str,
        connection: SpotifyConnection,
        priority: RequestPriority,
    ) -> Result<TokenRefresher<'_>, ImportFailure> {
        let raw = self.settings.get_raw().map_err(ImportFailure::Settings)?;
        Ok(TokenRefresher::new(
            &self.client,
            self.connections.as_ref(),
            user_id,
            (&raw.client_id, raw.client_secret.expose()),
            connection,
            priority,
        ))
    }

    /// The playlists the caller owns, and collaborative ones, each annotated
    /// with the imported mapping. Other followed playlists are left out:
    /// Spotify gives their songs only to their owner and collaborators. The id
    /// is fetched from `/me` when the link row does not carry it yet.
    pub async fn list_playlists(
        &self,
        user_id: &str,
    ) -> Result<SpotifyPlaylistListResponse, ImportFailure> {
        let stored = self.link(user_id).await?;
        let liked_access = SpotifyScopeAccess::from_ready(stored.reads_liked_songs());
        let follows_access = SpotifyScopeAccess::from_ready(stored.reads_followed_artists());
        let mut spotify_user_id = stored.spotify_user_id.clone();
        // The listing answers a person waiting on the page.
        let refresher = self.refresher(user_id, stored, RequestPriority::UserInitiated)?;
        if spotify_user_id.is_empty() {
            spotify_user_id = self.client.current_user(&refresher).await?.id;
        }
        let listed = self.client.user_playlists(&refresher).await?;
        // One item per endpoint is enough for the counts; fetch all three concurrently.
        let (liked_count, album_count, artist_count) = tokio::join!(
            async {
                if liked_access == SpotifyScopeAccess::Ready {
                    self.client
                        .saved_tracks_page(&refresher, 0, 1)
                        .await
                        .map(|page| page.total)
                        .unwrap_or_else(|error| {
                            tracing::warn!(?error, "spotify liked songs count unavailable");
                            None
                        })
                } else {
                    None
                }
            },
            async {
                if liked_access == SpotifyScopeAccess::Ready {
                    self.client
                        .saved_album_count(&refresher)
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!(?error, "spotify saved album count unavailable");
                            None
                        })
                } else {
                    None
                }
            },
            async {
                if follows_access == SpotifyScopeAccess::Ready {
                    self.client
                        .followed_artist_count(&refresher)
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!(?error, "spotify followed artist count unavailable");
                            None
                        })
                } else {
                    None
                }
            },
        );

        let mut imported: HashMap<String, String> = HashMap::new();
        let refs = self
            .playlists
            .source_refs_for(user_id)
            .await
            .map_err(SpotifyError::Store)?;
        for (source_ref, id) in refs {
            if let Some(pid) = source_ref.strip_prefix("spotify:") {
                imported.insert(pid.to_owned(), id);
            }
        }

        let liked_songs = SpotifyLikedSongs {
            access: liked_access,
            track_count: liked_count,
            imported_playlist_id: imported.get(LIKED_SONGS_REF).cloned(),
            synced: false,
        };
        let playlists = listed
            .into_iter()
            .filter(|playlist| {
                playlist.owner.id.as_deref() == Some(spotify_user_id.as_str())
                    || playlist.collaborative
            })
            .map(|playlist| SpotifyPlaylistItem {
                track_count: playlist_track_count(&playlist),
                cover_url: best_image_url(playlist.images.as_deref(), 250),
                imported_playlist_id: imported.get(&playlist.id).cloned(),
                synced: false,
                owner: playlist.owner.display_name.unwrap_or_default(),
                description: playlist.description.unwrap_or_default(),
                name: playlist.name,
                id: playlist.id,
            })
            .collect();
        Ok(SpotifyPlaylistListResponse {
            playlists,
            liked_songs,
            saved_albums: SpotifySavedAlbums {
                access: liked_access,
                album_count,
                importing: false,
                failure: None,
            },
            followed_artists: SpotifyFollowedArtists {
                access: follows_access,
                artist_count,
                importing: false,
                failure: None,
            },
        })
    }

    /// Ensure the internal record for one Spotify playlist: the
    /// existing id wins, else a record named
    /// `name` or `Spotify Playlist` under `spotify:{id}`.
    pub async fn ensure_playlist_record(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        name: &str,
    ) -> Result<String, SpotifyError> {
        let source_ref = format!("spotify:{spotify_playlist_id}");
        if let Some(existing) = self
            .playlists
            .get_by_source_ref(&source_ref, user_id)
            .await
            .map_err(SpotifyError::Store)?
        {
            return Ok(existing);
        }
        let name = if name.is_empty() {
            "Spotify Playlist"
        } else {
            name
        };
        self.playlists
            .create(user_id, name, &source_ref)
            .await
            .map_err(SpotifyError::Store)
    }

    /// Populate one playlist: fetch metadata + tracks, resolve MBIDs,
    /// replace the track rows wholesale, then persist the cover
    /// best-effort. Liked Songs ([`LIKED_SONGS_REF`]) reads every page of
    /// the user's liked songs, newest first, and has no cover. Returns the
    /// tracks written.
    ///
    /// A playlist whose sync was turned on after this import was queued is
    /// left to the sync: the replace would wipe what the sync recorded, so
    /// its pass is queued instead and nothing is written, the cover
    /// included. Sync is checked once before fetching to spare the reads,
    /// and again atomically in the same write transaction as the replace,
    /// so sync enablement can never race between check and overwrite.
    pub async fn populate_playlist(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
        cancel: &CancellationToken,
    ) -> Result<usize, ImportFailure> {
        if self.left_to_sync(playlist_id).await? {
            return Ok(0);
        }
        // The import runs as a queued job after the route has answered, so
        // it waits its turn on the rate row instead of failing when Spotify
        // asks for a pause.
        let refresher = self.refresher(
            user_id,
            self.link(user_id).await?,
            RequestPriority::BackgroundSync,
        )?;
        let (info, tracks) = if spotify_playlist_id == LIKED_SONGS_REF {
            (None, self.client.saved_tracks(&refresher).await?)
        } else {
            let (info, tracks) = tokio::join!(
                self.client.playlist(&refresher, spotify_playlist_id),
                self.client.playlist_tracks(&refresher, spotify_playlist_id)
            );
            (Some(info?), tracks?)
        };

        let album_mbid = self.resolve_albums(user_id, &tracks, cancel).await?;
        if cancel.is_cancelled() {
            return Err(ImportFailure::Spotify(SpotifyError::Busy));
        }

        let rows: Vec<ImportedTrack> = tracks
            .iter()
            .map(|track| {
                let resolved = track
                    .album
                    .as_ref()
                    .and_then(|album| album.id.as_deref())
                    .and_then(|id| album_mbid.get(id));
                let (group, title, pick) = resolved
                    .map(|album| (Some(album.group.clone()), album.title.clone(), album.pick))
                    .unwrap_or((None, None, None));
                let mut imported = ImportedTrack::from_spotify(track, group, pick);
                if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                    imported.album_name = title;
                }
                imported
            })
            .collect();
        let written = rows.len();
        if !self
            .playlists
            .replace_tracks_unless_synced(user_id, playlist_id, &rows, &self.syncs)
            .await?
        {
            return Ok(0);
        }
        if let Some(info) = &info
            && let CoverOutcome::Skipped(reason) = self
                .persist_cover(user_id, spotify_playlist_id, playlist_id, info)
                .await
        {
            tracing::debug!(%reason, "spotify playlist imported without a cover");
        }
        Ok(written)
    }

    /// Whether the playlist's sync is on, queueing its pass when it is.
    async fn left_to_sync(&self, playlist_id: &str) -> Result<bool, SpotifyError> {
        self.syncs.wake(playlist_id).await.map_err(|error| {
            if error.is_busy() {
                SpotifyError::Busy
            } else {
                SpotifyError::Store(error.to_string())
            }
        })
    }

    /// The release group of each Spotify album on the playlist, keyed by
    /// Spotify album id; an album nothing proves is left out. Every
    /// ISRC the playlist has for an album counts toward its proof. Saved
    /// overrides and fresh cached proofs are used first, then one batched
    /// `/ws/2/url` prefetch for the rest; a MusicBrainz failure stops the
    /// lookups for this import: the albums left are imported unresolved
    /// rather than waiting on a service that is down.
    async fn resolve_albums(
        &self,
        user_id: &str,
        tracks: &[EntryTrack],
        cancel: &CancellationToken,
    ) -> Result<HashMap<String, ResolvedAlbum>, ImportFailure> {
        let mut albums: Vec<(String, SpotifyAlbum)> = Vec::new();
        for track in tracks {
            let Some(album) = &track.album else { continue };
            let Some(album_id) = album.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let at = match albums.iter().position(|(id, _)| id == album_id) {
                Some(at) => at,
                None => {
                    albums.push((
                        album_id.to_owned(),
                        SpotifyAlbum {
                            title: album.name.clone().unwrap_or_default(),
                            artist: album
                                .artists
                                .iter()
                                .filter_map(|artist| artist.name.as_deref())
                                .find(|name| !name.is_empty())
                                .map_or_else(|| first_artist(track), str::to_owned),
                            kind: album.album_type.clone(),
                            total_tracks: album.total_tracks,
                            isrcs: BTreeSet::new(),
                            songs: BTreeSet::new(),
                        },
                    ));
                    albums.len() - 1
                }
            };
            if let Some(isrc) = track
                .external_ids
                .as_ref()
                .and_then(|ids| ids.isrc.as_deref())
            {
                albums[at].1.add_isrc(isrc);
            }
            if !track.name.trim().is_empty() {
                albums[at].1.songs.insert(track.name.clone());
            }
        }
        let ids: Vec<String> = albums.iter().map(|(id, _)| id.clone()).collect();
        let overrides = self
            .overrides
            .get_many(user_id, &ids)
            .await
            .map_err(|error| override_failure("read", error))?;
        let mut resolved = HashMap::new();
        for (id, album) in &overrides {
            insert_override(&mut resolved, id, album);
        }
        let unresolved_ids: Vec<String> = ids
            .iter()
            .filter(|id| !resolved.contains_key(*id))
            .cloned()
            .collect();
        let known = self.resolver.known_groups(&unresolved_ids).await;
        for (id, group) in &known {
            resolved.insert(
                id.clone(),
                ResolvedAlbum {
                    group: group.clone(),
                    title: None,
                    pick: None,
                },
            );
        }
        let lookup_ids: Vec<String> = unresolved_ids
            .into_iter()
            .filter(|id| !resolved.contains_key(id))
            .collect();
        if !lookup_ids.is_empty() {
            match self
                .resolver
                .spotify_album_urls(&lookup_ids, RequestPriority::BackgroundSync, cancel)
                .await
            {
                Ok(Some(proven)) => {
                    for (id, group) in proven {
                        resolved.insert(
                            id,
                            ResolvedAlbum {
                                group,
                                title: None,
                                pick: None,
                            },
                        );
                    }
                }
                Ok(None) => return Ok(resolved),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        unresolved = lookup_ids.len(),
                        "musicbrainz album url lookup failed; spotify albums imported without a release group"
                    );
                    return Ok(resolved);
                }
            }
        }
        for (index, (album_id, album)) in albums.iter().enumerate() {
            if resolved.contains_key(album_id) {
                continue;
            }
            match self
                .resolver
                .resolve_for_uncached(Some(album_id), album, RequestPriority::BackgroundSync)
                .await
            {
                Ok(Some(group)) => {
                    resolved.insert(
                        album_id.clone(),
                        ResolvedAlbum {
                            group,
                            title: None,
                            pick: None,
                        },
                    );
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        unresolved = albums.len() - index,
                        "musicbrainz failed; spotify albums imported without a release group"
                    );
                    break;
                }
            }
        }
        Ok(resolved)
    }

    /// The user's saved albums, each with the release group that proves
    /// it, in Spotify's order. An album proven before is taken from the
    /// cache; otherwise track 1's ISRC is tried first and track 2 is read
    /// only when track 1 did not prove the album. Track ISRCs are cached so
    /// re-imports never re-fetch unchanged tracks from Spotify.
    pub async fn saved_albums(
        &self,
        user_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<SavedAlbumMatch>, ImportFailure> {
        let refresher = self.refresher(
            user_id,
            self.link(user_id).await?,
            RequestPriority::BackgroundSync,
        )?;
        let albums = self.client.saved_albums(&refresher, cancel).await?;
        let album_ids: Vec<String> = albums
            .iter()
            .map(|album| album.id.clone())
            .filter(|id| !id.is_empty() && id.len() <= 64)
            .collect();
        let overrides = self
            .overrides
            .get_many(user_id, &album_ids)
            .await
            .map_err(|error| override_failure("read", error))?;
        let known_ids: Vec<String> = album_ids
            .iter()
            .filter(|id| !overrides.contains_key(*id))
            .cloned()
            .collect();
        let mut known = self.resolver.known_groups(&known_ids).await;
        let lookup_ids: Vec<String> = known_ids
            .iter()
            .filter(|id| {
                !known.contains_key(*id)
                    && (1..=64).contains(&id.len())
                    && id.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .cloned()
            .collect();
        if !lookup_ids.is_empty() {
            match self
                .resolver
                .spotify_album_urls(&lookup_ids, RequestPriority::BackgroundSync, cancel)
                .await
                .map_err(ImportFailure::MusicBrainz)?
            {
                Some(proven) => known.extend(proven),
                None => return Err(ImportFailure::Spotify(SpotifyError::Busy)),
            }
        }
        let mut found = Vec::with_capacity(albums.len());
        for album in albums {
            if cancel.is_cancelled() {
                return Err(ImportFailure::Spotify(SpotifyError::Busy));
            }
            let artist = album
                .artists
                .iter()
                .filter_map(|artist| artist.name.as_deref())
                .find(|name| !name.is_empty())
                .unwrap_or_default()
                .to_owned();
            let override_match = overrides.get(&album.id);
            let override_title = override_match
                .map(|found| found.album_title.clone())
                .filter(|title| !title.trim().is_empty());
            let group = if let Some(override_match) = override_match {
                Some(override_match.release_group_mbid.clone())
            } else if let Some(group) = known.get(&album.id) {
                Some(group.clone())
            } else {
                let tracks = album.tracks.map(|page| page.items).unwrap_or_default();
                let mut spotify = SpotifyAlbum {
                    title: album.name.clone(),
                    artist: artist.clone(),
                    kind: album.album_type,
                    total_tracks: album.total_tracks,
                    songs: tracks
                        .iter()
                        .map(|track| track.name.clone())
                        .filter(|name| !name.trim().is_empty())
                        .collect(),
                    isrcs: BTreeSet::new(),
                };
                let ids: Vec<&str> = tracks
                    .iter()
                    .filter_map(|track| track.id.as_deref())
                    .filter(|id| {
                        (1..=64).contains(&id.len())
                            && id.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                    .take(ISRC_SEARCHES)
                    .collect();
                let mut resolved = None;
                if let Some(&first_id) = ids.first() {
                    if let Some(isrc) = self.cached_or_fetch_isrc(&refresher, first_id).await? {
                        spotify.add_isrc(&isrc);
                    }
                    if ids.len() > 1 && !spotify.isrcs.is_empty() {
                        resolved = self
                            .resolver
                            .resolve_by_isrc_only(
                                Some(&album.id),
                                &spotify,
                                RequestPriority::BackgroundSync,
                            )
                            .await
                            .map_err(ImportFailure::MusicBrainz)?;
                    }
                }
                if resolved.is_none() {
                    for &id in ids.iter().skip(1) {
                        if cancel.is_cancelled() {
                            return Err(ImportFailure::Spotify(SpotifyError::Busy));
                        }
                        if let Some(isrc) = self.cached_or_fetch_isrc(&refresher, id).await? {
                            spotify.add_isrc(&isrc);
                        }
                    }
                    resolved = self
                        .resolver
                        .resolve_for_uncached(
                            Some(&album.id),
                            &spotify,
                            RequestPriority::BackgroundSync,
                        )
                        .await
                        .map_err(ImportFailure::MusicBrainz)?;
                }
                resolved
            };
            found.push(SavedAlbumMatch {
                title: override_title.unwrap_or(album.name),
                artist,
                group,
            });
        }
        Ok(found)
    }

    /// One Spotify track's ISRC, serving from `metadata-cache.db` before
    /// dialing out. Never caches a failed Spotify read.
    async fn cached_or_fetch_isrc(
        &self,
        refresher: &TokenRefresher<'_>,
        track_id: &str,
    ) -> Result<Option<String>, SpotifyError> {
        if let Some(cached) = self.resolver.cached_track_isrc(track_id).await {
            return Ok(cached);
        }
        let isrc = self.client.track_isrc(refresher, track_id).await?;
        self.resolver.cache_track_isrc(track_id, isrc.as_deref());
        Ok(isrc)
    }

    /// The artists the user follows on Spotify, each with the MusicBrainz
    /// artist MusicBrainz links its Spotify page to
    /// ([`AlbumResolver::spotify_artists`]), in Spotify's order.
    ///
    /// Uses the canonical MusicBrainz artist name when present, falling back
    /// to Spotify's non-empty name. Checks `cancel` across pagination and
    /// MusicBrainz batches.
    pub async fn followed_artists(
        &self,
        user_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<FollowedArtistMatch>, ImportFailure> {
        let refresher = self.refresher(
            user_id,
            self.link(user_id).await?,
            RequestPriority::BackgroundSync,
        )?;
        let artists = self.client.followed_artists(&refresher, cancel).await?;
        let ids: Vec<String> = artists.iter().map(|artist| artist.id.clone()).collect();
        let Some(proven) = self
            .resolver
            .spotify_artists(&ids, RequestPriority::BackgroundSync, cancel)
            .await
            .map_err(ImportFailure::MusicBrainz)?
        else {
            return Err(ImportFailure::Spotify(SpotifyError::Busy));
        };
        let mut found = Vec::with_capacity(artists.len());
        for artist in artists {
            let spotify_name = artist.name.trim().to_owned();
            match proven.get(artist.id.trim()) {
                Some(matched) => {
                    let name = if matched.name.is_empty() {
                        spotify_name
                    } else {
                        matched.name.clone()
                    };
                    found.push(FollowedArtistMatch {
                        name,
                        mbid: Some(matched.mbid.clone()),
                    });
                }
                None => found.push(FollowedArtistMatch {
                    name: spotify_name,
                    mbid: None,
                }),
            }
        }
        Ok(found)
    }

    /// User `user_id`'s account, read fresh; none when it is gone.
    pub async fn account(&self, user_id: &str) -> Result<Option<Principal>, SpotifyError> {
        self.syncs
            .owner(user_id)
            .await
            .map_err(|error| match error {
                droppedneedle_kernel::db::DbError::Busy { .. } => SpotifyError::Busy,
                other => SpotifyError::Store(other.to_string()),
            })
    }

    /// Store the picked provider image as the local cover. Any failure
    /// degrades and leaves the import untouched: artwork must never fail a
    /// playlist import, and no cover is normal.
    pub async fn persist_cover(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
        info: &PlaylistInfo,
    ) -> CoverOutcome {
        let Some(cover_url) = best_image_url(info.images.as_deref(), 250) else {
            return CoverOutcome::Skipped("no cover offered".to_owned());
        };
        let fetched = match self
            .client
            .fetch_cover(&cover_url, RequestPriority::BackgroundSync)
            .await
        {
            Ok(fetched) => fetched,
            Err(cause) => {
                return CoverOutcome::Skipped(format!(
                    "cover fetch failed for {spotify_playlist_id}: {cause:?}"
                ));
            }
        };
        let Some((data, content_type)) = fetched else {
            return CoverOutcome::Skipped(format!(
                "cover rejected for {spotify_playlist_id} ({cover_url})"
            ));
        };
        match self
            .playlists
            .set_imported_cover(user_id, playlist_id, &data, &content_type)
            .await
        {
            Ok(true) => CoverOutcome::Stored,
            Ok(false) => CoverOutcome::KeptExisting,
            Err(cause) => CoverOutcome::Skipped(format!("cover write failed: {cause}")),
        }
    }
}

/// One followed artist and the MusicBrainz artist it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedArtistMatch {
    /// The artist's name, as Spotify gives it.
    pub name: String,
    /// The MusicBrainz artist, lowercased; none when MusicBrainz links no
    /// one artist to its Spotify page.
    pub mbid: Option<String>,
}

/// One saved album and the release group that proves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedAlbumMatch {
    /// Album title, as Spotify gives it.
    pub title: String,
    /// The album's first artist.
    pub artist: String,
    /// The proven release group, lowercased; none when nothing proves one.
    pub group: Option<String>,
}

/// The track's first credited artist, the one MusicBrainz credits first.
fn first_artist(track: &EntryTrack) -> String {
    track
        .artists
        .iter()
        .filter_map(|artist| artist.name.as_deref())
        .find(|name| !name.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Comma-joined track artist names.
fn joined_artists(track: &EntryTrack) -> String {
    track
        .artists
        .iter()
        .filter_map(|artist| artist.name.as_deref())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}
