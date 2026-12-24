//! Spotify for the import: the user's tokens over the providers' Spotify
//! client.
//!
//! The calls themselves go through the `spotify` client in the providers
//! crate, which paces them on its rate row and rests the row on a 429.
//! What is kept here is what needs the user's link: the 60-second refresh
//! buffer with one refresh-then-retry on a 401, the paging, the
//! `items`/`tracks` track-count quirk (issue #353), the `track`/`item`
//! alias with `is_local` skips, and the cover fetch that never fails an
//! import.

use std::collections::HashSet;
use std::future::Future;

use tokio::sync::Mutex;

use super::spotify_oauth::SpotifyConnection;
use super::spotify_store::SqliteSpotifyLinks;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_providers::images::ImageClient;
use droppedneedle_providers::spotify::models::{
    EntryTrack, FollowedArtist, Image, PlaylistInfo, Profile, SavedAlbumInfo, SimplifiedPlaylist,
    TrackCount,
};
use droppedneedle_providers::spotify::{self, TokenGrant};
use droppedneedle_providers::{ProviderError, Providers, RequestPriority};

/// Seconds before expiry a token counts as expired.
pub const REFRESH_BUFFER_SECS: i64 = 60;
/// Network read bound for one playlist cover. Looser than the
/// storage cap on purpose: it only stops an unbounded wire read.
pub const MAX_COVER_FETCH_BYTES: usize = 5 * 1024 * 1024;

/// `clock`'s time in unix seconds; a clock before the epoch reads as zero.
pub fn now_unix_secs(clock: &dyn Clock) -> i64 {
    clock.now_unix().max(0)
}

/// Track count of a listed playlist. The
/// count lives under `items` on the current shape, with `tracks` null or
/// absent; the older shape used `tracks`. Neither with a total reads as 0.
pub fn playlist_track_count(playlist: &SimplifiedPlaylist) -> i64 {
    [&playlist.items, &playlist.tracks]
        .into_iter()
        .find_map(|count| match count {
            Some(TrackCount::Counted { total }) => Some(*total),
            _ => None,
        })
        .unwrap_or(0)
}

/// Pick the smallest image at least `min_size` wide, else the largest
/// (default floor 250).
pub fn best_image_url(images: Option<&[Image]>, min_size: i64) -> Option<String> {
    let mut sorted: Vec<&Image> = images.unwrap_or_default().iter().collect();
    sorted.sort_by_key(|image| image.width.unwrap_or(0));
    sorted
        .iter()
        .find(|image| image.width.unwrap_or(0) >= min_size)
        .or(sorted.last())
        .map(|image| image.url.clone())
}

/// Classified Spotify failure. Wire detail stays out; handlers map it to
/// 400 not-linked, 503 with the wait for a rate limit, or 502 fetch failure.
#[derive(Debug, Clone, PartialEq)]
pub enum SpotifyError {
    /// No link row, or the token flow cannot proceed.
    NotLinked,
    /// Upstream or network failure, or an answer that does not decode. The
    /// detail reaches the log only.
    Unavailable(String),
    /// Spotify refused the read (403): a permission the link was not
    /// granted, or a playlist the user no longer owns or joined.
    Forbidden,
    /// Spotify has no such playlist (404).
    NotFound,
    /// Spotify asked us to slow down.
    RateLimited {
        /// Whole seconds Spotify asked for, when it said.
        retry_after: Option<u64>,
    },
    /// A local store read or write failed. The detail reaches the log only.
    Store(String),
    /// The database was too busy to take a write; try again later.
    Busy,
}

/// A provider failure as the import sees it.
fn unavailable(what: &str, error: &ProviderError) -> SpotifyError {
    match error {
        ProviderError::RateLimited { .. } => SpotifyError::RateLimited {
            retry_after: error.retry_after_secs(),
        },
        ProviderError::Forbidden { .. } => SpotifyError::Forbidden,
        ProviderError::NotFound { .. } => SpotifyError::NotFound,
        _ => SpotifyError::Unavailable(format!("{what}: {error}")),
    }
}

/// The import's view of Spotify: the providers' Spotify client and the
/// image client its covers come through.
#[derive(Debug, Clone)]
pub struct SpotifyClient {
    api: spotify::SpotifyClient,
    images: ImageClient,
}

impl SpotifyClient {
    /// Over the shared providers.
    pub fn new(providers: &Providers) -> Self {
        Self {
            api: providers.spotify.clone(),
            images: providers.images.clone(),
        }
    }

    /// True when the token is missing or inside the refresh buffer
    /// (unparseable reads as expired).
    pub fn is_expired(expires_at_unix: i64, now_unix: i64) -> bool {
        if expires_at_unix <= 0 {
            return true;
        }
        now_unix >= expires_at_unix - REFRESH_BUFFER_SECS
    }

    /// The authorize page for one app, redirect URI and state, or `None`
    /// when the accounts address is unusable.
    pub fn authorize_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
        state: &str,
    ) -> Option<String> {
        self.api
            .authorize_url(client_id, redirect_uri, state)
            .map(String::from)
    }

    /// Exchange an OAuth code for tokens, for the callback a person waits
    /// on.
    pub async fn exchange_code(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect_uri: &str,
    ) -> Result<TokenGrant, SpotifyError> {
        self.api
            .exchange_code(
                client_id,
                client_secret,
                code,
                redirect_uri,
                RequestPriority::UserInitiated,
            )
            .await
            .map_err(|error| unavailable("token exchange", &error))
    }

    /// Refresh an access token at `priority`.
    async fn refresh(
        &self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
        priority: RequestPriority,
    ) -> Result<TokenGrant, SpotifyError> {
        if refresh_token.is_empty() {
            return Err(SpotifyError::NotLinked);
        }
        // Only a grant Spotify no longer honours (`invalid_grant`) means the
        // user's link is gone. Any other refusal is the app's: a wrong id
        // or secret, or a request Spotify will not take. No user can fix
        // that by connecting again, so it reads as Spotify out of reach.
        self.api
            .refresh(client_id, client_secret, refresh_token, priority)
            .await
            .map_err(|error| match error {
                ProviderError::Unauthorized { .. } => SpotifyError::NotLinked,
                ProviderError::BadRequest { status, .. } => {
                    tracing::warn!(
                        status,
                        "Spotify refused the app's credentials or token request; check the Spotify app settings"
                    );
                    SpotifyError::Unavailable(format!("token refresh refused ({status})"))
                }
                error => unavailable("token refresh", &error),
            })
    }

    /// One call with the refresher's token: refresh-then-once on a 401.
    async fn authed<T, F, Fut>(
        &self,
        refresher: &TokenRefresher<'_>,
        what: &str,
        call: F,
    ) -> Result<T, SpotifyError>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<T, ProviderError>>,
    {
        let token = refresher.valid_token().await?;
        let answer = match call(token.clone()).await {
            Err(ProviderError::Unauthorized { .. }) => {
                let token = refresher.refresh_after(&token).await?;
                call(token).await
            }
            answer => answer,
        };
        answer.map_err(|error| unavailable(what, &error))
    }

    /// Current user (`GET /me`).
    pub async fn current_user(
        &self,
        refresher: &TokenRefresher<'_>,
    ) -> Result<Profile, SpotifyError> {
        let priority = refresher.priority;
        self.authed(refresher, "/me", |token| async move {
            self.api.me(&token, priority).await
        })
        .await
    }

    /// The profile behind a fresh grant, for the OAuth callback. A
    /// transport failure is an error; an answer that is not a profile (a
    /// refusal, a body that does not decode) is logged and reads as none,
    /// so the link still lands and the listing asks again later.
    pub async fn profile(&self, access_token: &str) -> Result<Option<Profile>, SpotifyError> {
        match self
            .api
            .me(access_token, RequestPriority::UserInitiated)
            .await
        {
            Ok(profile) => Ok(Some(profile)),
            Err(error @ ProviderError::Transport { .. }) => {
                Err(unavailable("callback /me", &error))
            }
            Err(error) => {
                tracing::warn!(%error, "spotify callback /me unusable");
                Ok(None)
            }
        }
    }

    /// Every playlist the caller owns or follows, page by page. A list that
    /// moved while it was read (its total changed, or the pages ran out
    /// before it) is read once more and the second read kept, so a
    /// playlist pushed back past a page break is not missed. Spotify can
    /// still list one playlist on two pages, so each id is kept once, at
    /// its first place.
    pub async fn user_playlists(
        &self,
        refresher: &TokenRefresher<'_>,
    ) -> Result<Vec<SimplifiedPlaylist>, SpotifyError> {
        let (mut playlists, moved) = self.playlist_pages(refresher).await?;
        if moved {
            playlists = self.playlist_pages(refresher).await?.0;
        }
        let mut seen = HashSet::new();
        playlists.retain(|playlist| seen.insert(playlist.id.clone()));
        Ok(playlists)
    }

    /// One read of every page of the caller's playlists, and whether the
    /// list moved while it was read.
    async fn playlist_pages(
        &self,
        refresher: &TokenRefresher<'_>,
    ) -> Result<(Vec<SimplifiedPlaylist>, bool), SpotifyError> {
        let priority = refresher.priority;
        let mut playlists = Vec::new();
        let mut offset: i64 = 0;
        let mut total: Option<i64> = None;
        let mut moved = false;
        loop {
            let page = self
                .authed(refresher, "/me/playlists", |token| async move {
                    self.api.playlists_page(&token, offset, priority).await
                })
                .await?;
            moved |= total.is_some_and(|total| total != page.total);
            total = Some(page.total);
            let page_len = page.items.len();
            playlists.extend(page.items);
            if playlists.len() as i64 >= page.total {
                break;
            }
            if page_len == 0 {
                moved = true;
                break;
            }
            offset += spotify::PLAYLISTS_PAGE;
        }
        Ok((playlists, moved))
    }

    /// Playlist metadata.
    pub async fn playlist(
        &self,
        refresher: &TokenRefresher<'_>,
        playlist_id: &str,
    ) -> Result<PlaylistInfo, SpotifyError> {
        let priority = refresher.priority;
        self.authed(refresher, "playlist", |token| async move {
            self.api.playlist(&token, playlist_id, priority).await
        })
        .await
    }

    /// A playlist's version, `None` when Spotify sends none.
    pub async fn playlist_snapshot(
        &self,
        refresher: &TokenRefresher<'_>,
        playlist_id: &str,
    ) -> Result<Option<String>, SpotifyError> {
        let priority = refresher.priority;
        let version = self
            .authed(refresher, "playlist version", |token| async move {
                self.api
                    .playlist_version(&token, playlist_id, priority)
                    .await
            })
            .await?;
        Ok(version
            .snapshot_id
            .filter(|snapshot| (1..=128).contains(&snapshot.len())))
    }

    /// One page of Liked Songs from `offset`, newest first, with the same
    /// skips as a playlist's entries.
    pub async fn saved_tracks_page(
        &self,
        refresher: &TokenRefresher<'_>,
        offset: i64,
        limit: i64,
    ) -> Result<SavedPage, SpotifyError> {
        let priority = refresher.priority;
        let page = self
            .authed(refresher, "liked songs", |token| async move {
                self.api
                    .saved_tracks_page(&token, offset, limit, priority)
                    .await
            })
            .await?;
        let read = page.items.len();
        let tracks = page
            .items
            .into_iter()
            .filter_map(|saved| saved.track)
            .filter(importable)
            .collect();
        Ok(SavedPage {
            tracks,
            more: read > 0 && page.next.is_some(),
            total: page.total,
        })
    }

    /// Every Liked Song, newest first, page by page.
    pub async fn saved_tracks(
        &self,
        refresher: &TokenRefresher<'_>,
    ) -> Result<Vec<EntryTrack>, SpotifyError> {
        let mut tracks = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .saved_tracks_page(refresher, offset, LIKED_PAGE)
                .await?;
            tracks.extend(page.tracks);
            if !page.more {
                break;
            }
            offset += LIKED_PAGE;
        }
        Ok(tracks)
    }

    /// Playlist tracks, page by page. Each entry carries the track under
    /// `item` (new) or `track` (legacy alias); locals, id-less rows, and
    /// non-track types are skipped.
    pub async fn playlist_tracks(
        &self,
        refresher: &TokenRefresher<'_>,
        playlist_id: &str,
    ) -> Result<Vec<EntryTrack>, SpotifyError> {
        let priority = refresher.priority;
        let mut tracks = Vec::new();
        let mut offset: i64 = 0;
        loop {
            let page = self
                .authed(refresher, "playlist items", |token| async move {
                    self.api
                        .playlist_items_page(&token, playlist_id, offset, priority)
                        .await
                })
                .await?;
            let page_len = page.items.len();
            for entry in page.items {
                if entry.is_local {
                    continue;
                }
                let Some(track) = entry.track.or(entry.item) else {
                    continue;
                };
                if importable(&track) {
                    tracks.push(track);
                }
            }
            if page_len == 0 || page.next.is_none() {
                break;
            }
            offset += spotify::ITEMS_PAGE;
        }
        Ok(tracks)
    }

    /// How many albums the user saved, when Spotify says; one album is
    /// read for it.
    pub async fn saved_album_count(
        &self,
        refresher: &TokenRefresher<'_>,
    ) -> Result<Option<i64>, SpotifyError> {
        let priority = refresher.priority;
        let page = self
            .authed(refresher, "saved albums", |token| async move {
                self.api.saved_albums_page(&token, 0, 1, priority).await
            })
            .await?;
        Ok(page.total)
    }

    /// How many artists the user follows, when Spotify says; one artist is
    /// read for it.
    pub async fn followed_artist_count(
        &self,
        refresher: &TokenRefresher<'_>,
    ) -> Result<Option<i64>, SpotifyError> {
        let priority = refresher.priority;
        let page = self
            .authed(refresher, "followed artists", |token| async move {
                self.api
                    .followed_artists_page(&token, None, 1, priority)
                    .await
            })
            .await?
            .artists;
        Ok(page.total)
    }

    /// Every followed artist, page by page, in Spotify's order, guarded
    /// against cursor cycles and capped at [`MAX_FOLLOWED_ARTIST_PAGES`]
    /// pages (10,000 artists) against a looping upstream.
    pub async fn followed_artists(
        &self,
        refresher: &TokenRefresher<'_>,
        cancel: &CancellationToken,
    ) -> Result<Vec<FollowedArtist>, SpotifyError> {
        let priority = refresher.priority;
        let mut artists = Vec::new();
        let mut after: Option<String> = None;
        let mut seen_cursors: HashSet<String> = HashSet::new();
        for _ in 0..MAX_FOLLOWED_ARTIST_PAGES {
            if cancel.is_cancelled() {
                return Err(SpotifyError::Busy);
            }
            let cursor = after.clone();
            let page = self
                .authed(refresher, "followed artists", |token| {
                    let cursor = cursor.clone();
                    async move {
                        self.api
                            .followed_artists_page(&token, cursor.as_deref(), LIKED_PAGE, priority)
                            .await
                    }
                })
                .await?
                .artists;
            let read = page.items.len();
            artists.extend(page.items);
            if read == 0 || page.next.is_none() {
                break;
            }
            let Some(next_cursor) = page
                .cursors
                .and_then(|cursors| cursors.after)
                .filter(|cursor| !cursor.is_empty())
            else {
                break;
            };
            if !seen_cursors.insert(next_cursor.clone()) {
                tracing::warn!(
                    cursor = %next_cursor,
                    "spotify followed artists pagination repeated a cursor; stopping"
                );
                break;
            }
            after = Some(next_cursor);
        }
        Ok(artists)
    }

    /// Every saved album, page by page, in Spotify's order, capped at
    /// [`MAX_SAVED_ALBUM_PAGES`] pages against a looping upstream.
    pub async fn saved_albums(
        &self,
        refresher: &TokenRefresher<'_>,
        cancel: &CancellationToken,
    ) -> Result<Vec<SavedAlbumInfo>, SpotifyError> {
        let priority = refresher.priority;
        let mut albums = Vec::new();
        let mut offset = 0;
        for _ in 0..MAX_SAVED_ALBUM_PAGES {
            if cancel.is_cancelled() {
                return Err(SpotifyError::Busy);
            }
            let page = self
                .authed(refresher, "saved albums", |token| async move {
                    self.api
                        .saved_albums_page(&token, offset, LIKED_PAGE, priority)
                        .await
                })
                .await?;
            let read = page.items.len();
            albums.extend(page.items.into_iter().map(|saved| saved.album));
            if read == 0 || page.next.is_none() {
                break;
            }
            offset += LIKED_PAGE;
        }
        Ok(albums)
    }

    /// One track's ISRC, uppercased when well formed; none when Spotify
    /// gives none or doesn't hold the track.
    pub async fn track_isrc(
        &self,
        refresher: &TokenRefresher<'_>,
        track_id: &str,
    ) -> Result<Option<String>, SpotifyError> {
        let priority = refresher.priority;
        let track = self
            .authed(refresher, "track", |token| async move {
                self.api.track(&token, track_id, priority).await
            })
            .await;
        match track {
            Ok(track) => Ok(track
                .external_ids
                .and_then(|ids| ids.isrc)
                .and_then(|isrc| super::spotify_albums::clean_isrc(&isrc))),
            Err(SpotifyError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// A playlist image and its content type, read under
    /// [`MAX_COVER_FETCH_BYTES`] from Spotify's CDN with no redirect
    /// followed. Unusable answers are none; network errors propagate for
    /// the caller to degrade.
    pub async fn fetch_cover(
        &self,
        url: &str,
        priority: RequestPriority,
    ) -> Result<Option<(Vec<u8>, String)>, SpotifyError> {
        self.images
            .spotify_cover(url, MAX_COVER_FETCH_BYTES, priority)
            .await
            .map_err(|error| unavailable("cover fetch", &error))
    }
}

/// Liked Songs read per page (Spotify's maximum).
pub const LIKED_PAGE: i64 = 50;

/// Maximum pages read in one saved-albums import (200 * 50 = 10,000 albums).
const MAX_SAVED_ALBUM_PAGES: usize = 200;

/// Maximum pages read in one followed-artists import (200 * 50 = 10,000 artists).
const MAX_FOLLOWED_ARTIST_PAGES: usize = 200;

/// One page of Liked Songs.
#[derive(Debug)]
pub struct SavedPage {
    /// Its songs, newest first.
    pub tracks: Vec<EntryTrack>,
    /// Another page follows.
    pub more: bool,
    /// Liked Songs across every page, when Spotify says.
    pub total: Option<i64>,
}

/// Whether a track can be imported: a track (not an episode) with an id.
/// Spotify's ids are 22 characters; one past 64 is not a track id a later
/// read can name again.
fn importable(track: &EntryTrack) -> bool {
    (1..=64).contains(&track.id.as_deref().unwrap_or("").len())
        && track.kind.as_deref().unwrap_or("track") == "track"
}

/// Refreshing token holder behind the authed calls, at the priority of the
/// work it serves. Refresh writes the new tokens back to the connection
/// row, but only while the row exists: a refresh that lands after a
/// disconnect must not relink the account.
pub struct TokenRefresher<'a> {
    client: &'a SpotifyClient,
    connections: &'a SqliteSpotifyLinks,
    user_id: String,
    client_id: String,
    client_secret: String,
    priority: RequestPriority,
    cached: Mutex<SpotifyConnection>,
}

impl<'a> TokenRefresher<'a> {
    /// Wrap one user's link for work at `priority`.
    pub fn new(
        client: &'a SpotifyClient,
        connections: &'a SqliteSpotifyLinks,
        user_id: &str,
        (client_id, client_secret): (&str, &str),
        connection: SpotifyConnection,
        priority: RequestPriority,
    ) -> Self {
        Self {
            client,
            connections,
            user_id: user_id.to_owned(),
            client_id: client_id.to_owned(),
            client_secret: client_secret.to_owned(),
            priority,
            cached: Mutex::new(connection),
        }
    }

    /// Current usable token, refreshing first when expired. Serializes
    /// concurrent callers under the mutex and re-checks expiry once acquired.
    pub async fn valid_token(&self) -> Result<String, SpotifyError> {
        let mut connection = self.cached.lock().await;
        let now = now_unix_secs(self.connections.clock().as_ref());
        if !SpotifyClient::is_expired(connection.expires_at_unix, now) {
            return Ok(connection.access_token.clone());
        }
        self.refresh_locked(&mut connection).await
    }

    /// Refresh after `rejected_token` drew a 401; if a concurrent caller
    /// already replaced `rejected_token`, reuse the new token without another
    /// `POST /api/token`.
    async fn refresh_after(&self, rejected_token: &str) -> Result<String, SpotifyError> {
        let mut connection = self.cached.lock().await;
        if connection.access_token != rejected_token {
            let now = now_unix_secs(self.connections.clock().as_ref());
            if !SpotifyClient::is_expired(connection.expires_at_unix, now) {
                return Ok(connection.access_token.clone());
            }
        }
        self.refresh_locked(&mut connection).await
    }

    async fn refresh_locked(
        &self,
        connection: &mut SpotifyConnection,
    ) -> Result<String, SpotifyError> {
        let grant = self
            .client
            .refresh(
                &self.client_id,
                &self.client_secret,
                &connection.refresh_token,
                self.priority,
            )
            .await?;
        let updated = SpotifyConnection {
            access_token: grant.access_token.clone(),
            refresh_token: grant
                .refresh_token
                .unwrap_or_else(|| connection.refresh_token.clone()),
            expires_at_unix: now_unix_secs(self.connections.clock().as_ref())
                + grant.expires_in_secs,
            username: connection.username.clone(),
            spotify_user_id: connection.spotify_user_id.clone(),
            scopes: grant.scope.unwrap_or_else(|| connection.scopes.clone()),
        };
        let kept = self
            .connections
            .update_tokens_if_present(&self.user_id, &updated)
            .await?;
        if !kept {
            return Err(SpotifyError::NotLinked);
        }
        connection.clone_from(&updated);
        Ok(updated.access_token)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_kernel::runtime_config::crypto::Crypto;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{Providers, RequestPriority};

    use super::*;
    use crate::db::AcquireDb;

    const FOLLOWING_URL: &str = "http://127.0.0.1:9/spotify/me/following";

    fn test_refresher<'a>(
        client: &'a SpotifyClient,
        links: &'a SqliteSpotifyLinks,
    ) -> TokenRefresher<'a> {
        let now = now_unix_secs(links.clock().as_ref());
        let connection = SpotifyConnection {
            access_token: "tok".to_owned(),
            refresh_token: "ref".to_owned(),
            expires_at_unix: now + 3600,
            username: "listener".to_owned(),
            spotify_user_id: "u1".to_owned(),
            scopes: "user-follow-read".to_owned(),
        };
        TokenRefresher::new(
            client,
            links,
            "u1",
            ("cid", "csec"),
            connection,
            RequestPriority::BackgroundSync,
        )
    }

    #[tokio::test]
    async fn followed_artists_stops_on_repeated_cursor_and_cancellation() {
        let wire = Arc::new(ScriptedWire::new());
        // Page 1 returns cursor "c1"; page 2 repeats "c1" with `next` still set.
        wire.answer(
            FOLLOWING_URL,
            200,
            &[("content-type", "application/json")],
            r#"{"artists":{"items":[{"id":"a1","name":"One"}],"total":999,"next":"https://api.spotify.com/v1/me/following?after=c1","cursors":{"after":"c1"}}}"#,
        );
        wire.answer(
            FOLLOWING_URL,
            200,
            &[("content-type", "application/json")],
            r#"{"artists":{"items":[{"id":"a2","name":"Two"}],"total":999,"next":"https://api.spotify.com/v1/me/following?after=c1","cursors":{"after":"c1"}}}"#,
        );
        let providers = Providers::unpaced(wire.clone());
        let client = SpotifyClient::new(&providers);
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let db = AcquireDb::new(
            Db::scratch("spotify-cursor-guard").expect("scratch db"),
            clock,
        );
        let crypto = Arc::new(Crypto::from_key_bytes(&[7; 32]).expect("crypto"));
        let links = SqliteSpotifyLinks::new(db, crypto);
        let refresher = test_refresher(&client, &links);
        let cancel = CancellationToken::new();

        let artists = client
            .followed_artists(&refresher, &cancel)
            .await
            .expect("stops cleanly on repeated cursor");
        assert_eq!(artists.len(), 2);
        assert_eq!(
            wire.sent().len(),
            2,
            "must stop immediately once cursor repeats"
        );

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = client
            .followed_artists(&refresher, &cancelled)
            .await
            .expect_err("cancelled token stops before fetching");
        assert_eq!(err, SpotifyError::Busy);
    }
}
