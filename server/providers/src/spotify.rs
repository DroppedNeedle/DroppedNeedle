//! Spotify: the accounts host (the authorize page and the token grants),
//! the Web API reads a playlist import makes, and short-link resolution.
//!
//! Web API and accounts calls send through the executor on the `spotify` rate
//! row, at the priority the caller names; short links (`spotify.link` and
//! `spotify.app.link`) send on the separate `spotify-links` row. Spotify counts
//! calls per app in a rolling 30-second window and answers 429 with
//! `Retry-After` past it; the executor turns that wait into a cooldown on the
//! row. The caller holds the user's tokens and refreshes them: an expired token
//! is [`ProviderError::Unauthorized`]. The wire shapes are in
//! `spotify/models.rs`; the playlist covers come through
//! [`ImageClient::spotify_cover`](crate::images::ImageClient::spotify_cover).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use base64::Engine as _;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::RequestPriority;
use crate::cache::CacheKey;
use crate::client::{decode, parse_base, unusable_base};
use crate::error::{MAX_RETRY_AFTER, ProviderError};
use crate::executor::{
    Answer, Backoff, Executor, Redirects, Request, Spec, Url, standard_classify,
};

pub mod models;

use models::{
    EntryPage, EntryTrack, FollowedArtistsPage, PlaylistInfo, PlaylistPage, PlaylistVersion,
    Profile, SavedAlbumPage, SavedTrackPage, TokenAnswer, TokenRefusal,
};

/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "spotify";
/// The provider name errors carry for short links, and their rate row.
pub const LINKS_SOURCE: &str = "spotify-links";
/// Spotify Web API root.
pub const API_BASE: &str = "https://api.spotify.com/v1";
/// Spotify accounts origin: the authorize page and the token grants.
pub const ACCOUNTS_BASE: &str = "https://accounts.spotify.com";
/// Spotify's short-link origin (`spotify.link`), which song links follow.
pub const LINKS_BASE: &str = "https://spotify.link";
/// The one host a short link may send its reader on to.
const APP_LINK_HOST: &str = "spotify.app.link";
/// The host a Spotify track web URL lives on (parsed from redirects or HTML,
/// never fetched).
const OPEN_SPOTIFY_HOST: &str = "open.spotify.com";
/// Largest short-link page read; the page is about 8 KiB.
const MAX_LINK_PAGE_BYTES: usize = 64 * 1024;
/// OAuth scopes the import asks for. `user-library-read` reads Liked
/// Songs and saved albums, `user-follow-read` followed artists.
pub const SCOPES: &str = "playlist-read-private playlist-read-collaborative user-read-private \
     user-library-read user-follow-read";
/// The scope that reads Liked Songs.
pub const LIKED_SONGS_SCOPE: &str = "user-library-read";
/// The scope that reads followed artists.
pub const FOLLOWED_ARTISTS_SCOPE: &str = "user-follow-read";
/// Largest Web API or accounts answer read.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Playlists read per page of the caller's list (Spotify's maximum).
pub const PLAYLISTS_PAGE: i64 = 50;
/// Entries read per page of one playlist (Spotify's maximum).
pub const ITEMS_PAGE: i64 = 100;

/// Characters a query value keeps as they are (RFC 3986 unreserved);
/// everything else is percent-encoded.
const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Spotify on the wire: the standard status rules. Spotify normally names
/// its wait on a 429; one that does not rests the row a few seconds,
/// doubling. A long wait it names (an app over its allowance) is kept up
/// to an hour.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(2),
        max: Duration::from_secs(60),
    },
    retry_after_cap: Duration::from_secs(3600),
    classify: standard_classify,
};

/// The accounts host's token grants: as [`SPEC`], on the same row, with the
/// refusals read by [`accounts_classify`].
pub static ACCOUNTS_SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(2),
        max: Duration::from_secs(60),
    },
    retry_after_cap: Duration::from_secs(3600),
    classify: accounts_classify,
};

/// Spotify short links (`spotify.link` and `spotify.app.link`) on the wire:
/// standard status rules on their own rate row, isolated from the Web API.
pub static LINKS_SPEC: Spec = Spec {
    source: LINKS_SOURCE,
    health_key: LINKS_SOURCE,
    timeout: Duration::from_secs(10),
    max_body: MAX_LINK_PAGE_BYTES,
    retry_after_default: Backoff::Exponential {
        base: Duration::from_secs(2),
        max: Duration::from_secs(60),
    },
    retry_after_cap: MAX_RETRY_AFTER,
    classify: standard_classify,
};

/// The token grant's refusals (RFC 6749 section 5.2). A grant Spotify no
/// longer honours (`invalid_grant`: a refresh token revoked, or the app's
/// access removed) is [`ProviderError::Unauthorized`]. Any other refusal,
/// such as `invalid_client` for a wrong app id or secret, is
/// [`ProviderError::BadRequest`], a 401 included: the RFC answers a client
/// that failed Basic authentication with one, and it says nothing about
/// the user's grant.
fn accounts_classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let reply = answer.reply;
    let status = reply.status();
    if !matches!(status, 400 | 401) {
        return standard_classify(answer);
    }
    let refusal = serde_json::from_slice::<TokenRefusal>(reply.bytes()).ok();
    Err(match refusal {
        Some(refusal) if refusal.error == "invalid_grant" => {
            ProviderError::Unauthorized { provider: SOURCE }
        }
        _ => ProviderError::BadRequest {
            provider: SOURCE,
            status,
        },
    })
}

/// A token grant from the accounts host. Debug is hand-written: the tokens
/// never appear in debug output.
#[derive(Clone, PartialEq)]
pub struct TokenGrant {
    /// Fresh access token.
    pub access_token: String,
    /// Rotated refresh token, when the grant carries one.
    pub refresh_token: Option<String>,
    /// Lifetime in seconds (default 3600).
    pub expires_in_secs: i64,
    /// The scopes granted, space separated, when the grant names them.
    pub scope: Option<String>,
}

impl std::fmt::Debug for TokenGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenGrant")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in_secs", &self.expires_in_secs)
            .field("scope", &self.scope)
            .finish()
    }
}

impl From<TokenAnswer> for TokenGrant {
    fn from(answer: TokenAnswer) -> Self {
        Self {
            access_token: answer.access_token,
            refresh_token: answer.refresh_token,
            expires_in_secs: answer.expires_in.unwrap_or(3600),
            scope: answer.scope,
        }
    }
}

/// A short link's one safe hop: to `spotify.app.link` over https on the default
/// port, or on the short link's own origin. Credentials are never followed.
fn link_hop(from: &Url, to: &Url) -> Option<Url> {
    if !to.username().is_empty() || to.password().is_some() {
        return None;
    }
    let app_link = to.scheme() == "https"
        && to.port().is_none()
        && to
            .domain()
            .is_some_and(|host| host.eq_ignore_ascii_case(APP_LINK_HOST));
    let mut next = to.clone();
    next.set_fragment(None);
    (app_link || to.origin() == from.origin()).then_some(next)
}

/// Whether `segment` is a Spotify locale path prefix (`intl-<locale>`).
fn is_intl_segment(segment: &str) -> bool {
    segment.strip_prefix("intl-").is_some_and(|locale| {
        !locale.is_empty()
            && locale.len() <= 16
            && locale
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// A Spotify track id: 22 base-62 characters.
fn spotify_track_id(id: &str) -> Option<String> {
    (id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| id.to_owned())
}

/// The track id carried by an `https://open.spotify.com/track/<id>` or
/// `https://open.spotify.com/intl-<locale>/track/<id>` URL on the default port
/// with no credentials.
fn open_spotify_track_url(url: &Url) -> Option<String> {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !url
            .domain()
            .is_some_and(|host| host.eq_ignore_ascii_case(OPEN_SPOTIFY_HOST))
    {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["track", id] => spotify_track_id(id),
        [intl, "track", id] if is_intl_segment(intl) => spotify_track_id(id),
        _ => None,
    }
}

/// The Spotify track a short link's page sends the browser to: the id of
/// every `https://open.spotify.com/track/` or
/// `https://open.spotify.com/intl-<locale>/track/` address on it, when
/// they all name the same 22-character id.
fn page_track(page: &[u8]) -> Option<String> {
    const ORIGIN: &str = "https://open.spotify.com/";
    const TRACK: &str = "track/";
    let page = String::from_utf8_lossy(page);
    let mut ids = page.match_indices(ORIGIN).filter_map(|(at, _)| {
        let rest = &page[at + ORIGIN.len()..];
        let after_track = if let Some(after) = rest.strip_prefix(TRACK) {
            after
        } else if rest.starts_with("intl-") {
            let slash = rest.find('/')?;
            if !is_intl_segment(&rest[..slash]) {
                return None;
            }
            rest[slash + 1..].strip_prefix(TRACK)?
        } else {
            return None;
        };
        let id: String = after_track
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        Some(spotify_track_id(&id))
    });
    let first = ids.next()??;
    ids.all(|id| id.as_deref() == Some(first.as_str()))
        .then_some(first)
}

/// How long before its expiry an app token is replaced.
const APP_TOKEN_MARGIN: Duration = Duration::from_secs(60);

/// The app token reads reuse until it nears its expiry, for one app.
struct AppToken {
    /// The client id and a tag of the secret it was granted for.
    app: String,
    access_token: String,
    replace_at: tokio::time::Instant,
}

/// The Spotify client. Built once with the providers; cheap to clone.
#[derive(Clone)]
pub struct SpotifyClient {
    executor: Executor,
    accounts: Executor,
    links: Executor,
    api_base: Option<Url>,
    accounts_base: Option<Url>,
    links_base: Option<Url>,
    app_token: Arc<Mutex<Option<AppToken>>>,
}

impl std::fmt::Debug for SpotifyClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpotifyClient")
            .field("api_base", &self.api_base)
            .field("accounts_base", &self.accounts_base)
            .field("links_base", &self.links_base)
            .finish_non_exhaustive()
    }
}

impl SpotifyClient {
    /// Calls through `executor` to the Web API at `api_base`, through
    /// `accounts` to the accounts host at `accounts_base`, and through `links`
    /// to short links at `links_base`.
    #[must_use]
    pub fn new(
        executor: Executor,
        accounts: Executor,
        links: Executor,
        api_base: &str,
        accounts_base: &str,
        links_base: &str,
    ) -> Self {
        Self {
            executor,
            accounts,
            links,
            api_base: parse_base(api_base, SOURCE),
            accounts_base: parse_base(accounts_base, SOURCE),
            links_base: parse_base(links_base, LINKS_SOURCE),
            app_token: Arc::new(Mutex::new(None)),
        }
    }

    /// The authorize page for one app, redirect URI and state, or `None`
    /// when the accounts address is unusable.
    #[must_use]
    pub fn authorize_url(&self, client_id: &str, redirect_uri: &str, state: &str) -> Option<Url> {
        let mut url = self.accounts_base.clone()?;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .push("authorize");
        let query = [
            ("client_id", client_id),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri),
            ("scope", SCOPES),
            ("state", state),
        ]
        .iter()
        .map(|(key, value)| format!("{key}={}", utf8_percent_encode(value, UNRESERVED)))
        .collect::<Vec<_>>()
        .join("&");
        url.set_query(Some(&query));
        Some(url)
    }

    /// Exchange an OAuth code for tokens.
    ///
    /// # Errors
    ///
    /// The executor's typed failure, or a payload error for an answer that
    /// does not decode.
    pub async fn exchange_code(
        &self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect_uri: &str,
        priority: RequestPriority,
    ) -> Result<TokenGrant, ProviderError> {
        self.token(
            client_id,
            client_secret,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
            ],
            priority,
        )
        .await
    }

    /// Refresh an access token.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::exchange_code`]; a refresh token Spotify no
    /// longer honours is [`ProviderError::Unauthorized`].
    pub async fn refresh(
        &self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
        priority: RequestPriority,
    ) -> Result<TokenGrant, ProviderError> {
        self.token(
            client_id,
            client_secret,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ],
            priority,
        )
        .await
    }

    /// An access token for the app itself (the client credentials grant),
    /// for reads that need no user. One is reused until a minute before it
    /// expires, or until the app's id or secret changes.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::exchange_code`].
    pub async fn app_token(
        &self,
        client_id: &str,
        client_secret: &str,
        priority: RequestPriority,
    ) -> Result<String, ProviderError> {
        let app = format!("{client_id}:{}", CacheKey::secret_tag(client_secret));
        let mut held = self.app_token.lock().await;
        if let Some(token) = held.as_ref()
            && token.app == app
            && token.replace_at > tokio::time::Instant::now()
        {
            return Ok(token.access_token.clone());
        }
        let grant = self
            .token(
                client_id,
                client_secret,
                &[("grant_type", "client_credentials")],
                priority,
            )
            .await?;
        let lifetime = Duration::from_secs(u64::try_from(grant.expires_in_secs).unwrap_or(0));
        *held = Some(AppToken {
            app,
            access_token: grant.access_token.clone(),
            replace_at: tokio::time::Instant::now() + lifetime.saturating_sub(APP_TOKEN_MARGIN),
        });
        Ok(grant.access_token)
    }

    /// One track (`GET /tracks/{id}`) read with the app's own token
    /// ([`SpotifyClient::app_token`]). A token Spotify refuses is dropped,
    /// so the next read asks for a new one.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::track`].
    pub async fn app_track(
        &self,
        client_id: &str,
        client_secret: &str,
        track_id: &str,
        priority: RequestPriority,
    ) -> Result<EntryTrack, ProviderError> {
        let token = self.app_token(client_id, client_secret, priority).await?;
        let read = self.track(&token, track_id, priority).await;
        if matches!(read, Err(ProviderError::Unauthorized { .. })) {
            let mut held = self.app_token.lock().await;
            if held.as_ref().is_some_and(|held| held.access_token == token) {
                *held = None;
            }
        }
        read
    }

    /// The track Spotify short link `code` (`spotify.link/{code}`) leads
    /// to, read from a direct `open.spotify.com` track redirect or from the
    /// page returned after at most one safe hop to `spotify.app.link`; `None`
    /// when `code` is malformed or the link leads nowhere else or to anything
    /// but one track. `open.spotify.com` is never fetched.
    ///
    /// Checked on 2026-12-18: a short link answers a 307 to
    /// `spotify.app.link/{code}`, whose page sends the browser to
    /// `https://open.spotify.com/track/{id}` (or redirects directly to it).
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn short_link(
        &self,
        code: &str,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        if code.is_empty() || code.len() > 40 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(None);
        }
        let base = self
            .links_base
            .as_ref()
            .ok_or_else(|| unusable_base(LINKS_SOURCE))?;
        let mut from = base.clone();
        from.set_query(None);
        from.set_fragment(None);
        from.path_segments_mut()
            .map_err(|()| unusable_base(LINKS_SOURCE))?
            .pop_if_empty()
            .push(code);
        let request = Request::get(base, &[code], &[])
            .map_err(|_| unusable_base(LINKS_SOURCE))?
            .max_body(MAX_LINK_PAGE_BYTES)
            .redirects(Redirects::Return);
        let reply = match self.links.send(request, priority).await {
            Ok(reply) => reply,
            Err(ProviderError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        if !(300..400).contains(&reply.status()) {
            return Ok(page_track(reply.bytes()));
        }
        let Some(location) = reply
            .header("location")
            .and_then(|location| from.join(location).ok())
        else {
            return Ok(None);
        };
        if let Some(id) = open_spotify_track_url(&location) {
            return Ok(Some(id));
        }
        let Some(next) = link_hop(&from, &location) else {
            return Ok(None);
        };
        let hop = Request::get_url(next.clone())
            .max_body(MAX_LINK_PAGE_BYTES)
            .redirects(Redirects::Return)
            .public_only(reply.peer_public() == Some(true));
        let reply = match self.links.send(hop, priority).await {
            Ok(reply) => reply,
            Err(ProviderError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        if (300..400).contains(&reply.status()) {
            let location = reply
                .header("location")
                .and_then(|location| next.join(location).ok());
            return Ok(location.as_ref().and_then(open_spotify_track_url));
        }
        Ok(page_track(reply.bytes()))
    }

    /// One Basic-auth grant on the accounts host.
    async fn token(
        &self,
        client_id: &str,
        client_secret: &str,
        form: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<TokenGrant, ProviderError> {
        let base = self
            .accounts_base
            .as_ref()
            .ok_or_else(|| unusable_base(SOURCE))?;
        let form = form
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let credentials = base64::engine::general_purpose::STANDARD
            .encode(format!("{client_id}:{client_secret}"));
        let request = Request::post_form(base, &["api", "token"], form)
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Basic {credentials}"));
        let reply = self.accounts.send(request, priority).await?;
        let answer: TokenAnswer = decode(&reply)?;
        Ok(TokenGrant::from(answer))
    }

    /// The user `access_token` belongs to (`GET /me`).
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::exchange_code`]; an expired token is
    /// [`ProviderError::Unauthorized`].
    pub async fn me(
        &self,
        access_token: &str,
        priority: RequestPriority,
    ) -> Result<Profile, ProviderError> {
        self.get(access_token, &["me"], &[], priority).await
    }

    /// One page of the caller's playlists (`GET /me/playlists`), from
    /// `offset`, [`PLAYLISTS_PAGE`] at a time.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn playlists_page(
        &self,
        access_token: &str,
        offset: i64,
        priority: RequestPriority,
    ) -> Result<PlaylistPage, ProviderError> {
        let (limit, offset) = (PLAYLISTS_PAGE.to_string(), offset.to_string());
        self.get(
            access_token,
            &["me", "playlists"],
            &[("limit", &limit), ("offset", &offset)],
            priority,
        )
        .await
    }

    /// One playlist's metadata (`GET /playlists/{id}`).
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn playlist(
        &self,
        access_token: &str,
        playlist_id: &str,
        priority: RequestPriority,
    ) -> Result<PlaylistInfo, ProviderError> {
        self.get(
            access_token,
            &["playlists", playlist_id],
            &[("fields", "id,name,images,tracks.total")],
            priority,
        )
        .await
    }

    /// A playlist's version (`GET /playlists/{id}?fields=snapshot_id`),
    /// which changes when its songs do. Snapshot check from Meliadolin's
    /// PR 832.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn playlist_version(
        &self,
        access_token: &str,
        playlist_id: &str,
        priority: RequestPriority,
    ) -> Result<PlaylistVersion, ProviderError> {
        self.get(
            access_token,
            &["playlists", playlist_id],
            &[("fields", "snapshot_id")],
            priority,
        )
        .await
    }

    /// One page of the caller's Liked Songs (`GET /me/tracks`), from
    /// `offset`, `limit` (1 to 50) at a time. Needs the
    /// [`LIKED_SONGS_SCOPE`]; without it Spotify answers 403.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn saved_tracks_page(
        &self,
        access_token: &str,
        offset: i64,
        limit: i64,
        priority: RequestPriority,
    ) -> Result<SavedTrackPage, ProviderError> {
        let (limit, offset) = (limit.clamp(1, 50).to_string(), offset.to_string());
        self.get(
            access_token,
            &["me", "tracks"],
            &[("limit", &limit), ("offset", &offset)],
            priority,
        )
        .await
    }

    /// One page of the caller's saved albums (`GET /me/albums`), from
    /// `offset`, `limit` (1 to 50) at a time. Needs the
    /// [`LIKED_SONGS_SCOPE`], as Liked Songs do.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn saved_albums_page(
        &self,
        access_token: &str,
        offset: i64,
        limit: i64,
        priority: RequestPriority,
    ) -> Result<SavedAlbumPage, ProviderError> {
        let (limit, offset) = (limit.clamp(1, 50).to_string(), offset.to_string());
        self.get(
            access_token,
            &["me", "albums"],
            &[("limit", &limit), ("offset", &offset)],
            priority,
        )
        .await
    }

    /// One page of the caller's followed artists (`GET /me/following`,
    /// `type=artist`), after the cursor `after` (none for the first),
    /// `limit` (1 to 50) at a time. Needs the [`FOLLOWED_ARTISTS_SCOPE`].
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn followed_artists_page(
        &self,
        access_token: &str,
        after: Option<&str>,
        limit: i64,
        priority: RequestPriority,
    ) -> Result<FollowedArtistsPage, ProviderError> {
        let limit = limit.clamp(1, 50).to_string();
        let mut query = vec![("type", "artist"), ("limit", limit.as_str())];
        if let Some(after) = after {
            query.push(("after", after));
        }
        self.get(access_token, &["me", "following"], &query, priority)
            .await
    }

    /// One track (`GET /tracks/{id}`), readable with an app token.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`]; an id Spotify does not hold is
    /// [`ProviderError::NotFound`].
    pub async fn track(
        &self,
        access_token: &str,
        track_id: &str,
        priority: RequestPriority,
    ) -> Result<EntryTrack, ProviderError> {
        self.get(access_token, &["tracks", track_id], &[], priority)
            .await
    }

    /// One page of a playlist's entries (`GET /playlists/{id}/items`), from
    /// `offset`, [`ITEMS_PAGE`] at a time. The older `/tracks` endpoint is
    /// deprecated and 403s for development-mode apps after the March 2026
    /// migration: never switch this back.
    ///
    /// # Errors
    ///
    /// As [`SpotifyClient::me`].
    pub async fn playlist_items_page(
        &self,
        access_token: &str,
        playlist_id: &str,
        offset: i64,
        priority: RequestPriority,
    ) -> Result<EntryPage, ProviderError> {
        let (limit, offset) = (ITEMS_PAGE.to_string(), offset.to_string());
        self.get(
            access_token,
            &["playlists", playlist_id, "items"],
            &[("limit", &limit), ("offset", &offset)],
            priority,
        )
        .await
    }

    /// One authenticated Web API GET of `path`. Each path value is one
    /// segment, so an id from a request cannot add a path or a query.
    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        access_token: &str,
        path: &[&str],
        query: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<T, ProviderError> {
        let base = self
            .api_base
            .as_ref()
            .ok_or_else(|| unusable_base(SOURCE))?;
        let request = Request::get(base, path, query)
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Bearer {access_token}"));
        let reply = self.executor.send(request, priority).await?;
        decode(&reply)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::executor::Method;
    use crate::test_support::{Scripted, ScriptedWire};
    use crate::{ProviderEndpoints, ProviderError, Providers, RequestPriority};

    /// A token Spotify refuses (a rotated secret, a revoked app) is not
    /// used again: the next read asks for a new one.
    #[tokio::test]
    async fn a_refused_app_token_is_not_used_again() {
        let wire = Arc::new(ScriptedWire::new());
        for token in ["first", "second"] {
            wire.on(
                Method::Post,
                "http://fake/accounts/api/token",
                Scripted::Answer {
                    status: 200,
                    headers: Vec::new(),
                    body: format!(r#"{{"access_token":"{token}","expires_in":3600}}"#).into_bytes(),
                },
            );
        }
        let track = "http://fake/api/tracks/1a2B3c4D5e6F7g8H9i0JkL";
        wire.answer(track, 401, &[], r#"{"error":{"status":401}}"#);
        wire.answer(
            track,
            200,
            &[],
            r#"{"id":"1a2B3c4D5e6F7g8H9i0JkL","name":"Opener"}"#,
        );
        let providers = Providers::unpaced_at(
            wire.clone(),
            ProviderEndpoints {
                spotify_api: "http://fake/api".to_owned(),
                spotify_accounts: "http://fake/accounts".to_owned(),
                ..ProviderEndpoints::closed()
            },
        );
        let read = || {
            providers.spotify.app_track(
                "client",
                "secret",
                "1a2B3c4D5e6F7g8H9i0JkL",
                RequestPriority::UserInitiated,
            )
        };

        assert!(matches!(
            read().await,
            Err(ProviderError::Unauthorized { .. })
        ));
        assert_eq!(read().await.expect("read with a new token").name, "Opener");
        let bearers: Vec<String> = wire
            .sent()
            .into_iter()
            .filter(|sent| sent.url.as_str() == track)
            .filter_map(|sent| {
                sent.headers
                    .into_iter()
                    .find(|(name, _)| name == "authorization")
                    .map(|(_, value)| value)
            })
            .collect();
        assert_eq!(bearers, ["Bearer first", "Bearer second"]);
    }

    /// A short link is read from the page its one hop to
    /// `spotify.app.link` answers, and counts only when that page names one
    /// track. A hop anywhere else is never taken.
    #[tokio::test]
    async fn a_short_link_is_read_from_its_one_hop() {
        let wire = Arc::new(ScriptedWire::new());
        let page = |ids: &[&str]| {
            ids.iter()
                .map(|id| format!(r#"<a href="https://open.spotify.com/track/{id}?si=x">"#))
                .collect::<String>()
        };
        wire.mark_peer_public("http://fake/links/Track1");
        for (code, to) in [
            ("Track1", "https://spotify.app.link/Track1?_p=x"),
            ("Intl1", "https://spotify.app.link/Intl1"),
            ("IntlConflict", "https://spotify.app.link/IntlConflict"),
            ("Hop1Loc", "https://spotify.app.link/Hop1Loc"),
            ("Hop1Intl", "https://spotify.app.link/Hop1Intl"),
            ("Hop1NonTrack", "https://spotify.app.link/Hop1NonTrack"),
            ("Hop1NotFound", "https://spotify.app.link/Hop1NotFound"),
            (
                "Hop0Loc",
                "https://open.spotify.com/track/1a2B3c4D5e6F7g8H9i0JkL?si=x",
            ),
            (
                "Hop0Intl",
                "https://open.spotify.com/intl-de/track/1a2B3c4D5e6F7g8H9i0JkL",
            ),
            (
                "Hop0Album",
                "https://open.spotify.com/album/1a2B3c4D5e6F7g8H9i0JkL",
            ),
            ("Two1", "https://spotify.app.link/Two1"),
            ("Away1", "https://spotify.app.link.example.test/Away1"),
            ("Cred1", "https://user:pass@spotify.app.link/Cred1"),
            ("Http1", "http://spotify.app.link/Http1"),
            ("Port1", "https://spotify.app.link:8443/Port1"),
        ] {
            wire.answer(
                &format!("http://fake/links/{code}"),
                307,
                &[("location", to)],
                Vec::new(),
            );
        }
        let one = "1a2B3c4D5e6F7g8H9i0JkL";
        let two = "2a2B3c4D5e6F7g8H9i0JkL";
        wire.answer(
            "https://spotify.app.link/Track1",
            200,
            &[],
            page(&[one, one]),
        );
        wire.answer(
            "https://spotify.app.link/Intl1",
            200,
            &[],
            format!(r#"<a href="https://open.spotify.com/intl-de/track/{one}?si=x">"#),
        );
        wire.answer(
            "https://spotify.app.link/IntlConflict",
            200,
            &[],
            format!(
                r#"<a href="https://open.spotify.com/intl-de/track/{one}"><a href="https://open.spotify.com/track/{two}">"#
            ),
        );
        wire.answer(
            "https://spotify.app.link/Hop1Loc",
            302,
            &[(
                "location",
                "https://open.spotify.com/track/1a2B3c4D5e6F7g8H9i0JkL?si=hop1",
            )],
            Vec::new(),
        );
        wire.answer(
            "https://spotify.app.link/Hop1Intl",
            302,
            &[(
                "location",
                "https://open.spotify.com/intl-de/track/1a2B3c4D5e6F7g8H9i0JkL",
            )],
            Vec::new(),
        );
        wire.answer(
            "https://spotify.app.link/Hop1NonTrack",
            302,
            &[("location", "https://spotify.app.link/Loop")],
            Vec::new(),
        );
        wire.answer(
            "https://spotify.app.link/Hop1NotFound",
            404,
            &[],
            Vec::new(),
        );
        wire.answer("https://spotify.app.link/Two1", 200, &[], page(&[one, two]));
        wire.answer(
            "http://fake/links/Album1",
            200,
            &[],
            "https://open.spotify.com/album/x",
        );
        wire.answer("http://fake/links/Missing0", 404, &[], Vec::new());
        wire.answer(
            "http://fake/links/Rate429",
            429,
            &[("retry-after", "30")],
            Vec::new(),
        );
        let providers = Providers::unpaced_at(
            wire.clone(),
            ProviderEndpoints {
                spotify_links: "http://fake/links".to_owned(),
                ..ProviderEndpoints::closed()
            },
        );
        let read = |code| {
            providers
                .spotify
                .short_link(code, RequestPriority::UserInitiated)
        };

        assert_eq!(read("Track1").await.ok().flatten().as_deref(), Some(one));
        assert_eq!(
            read("Intl1").await.ok().flatten().as_deref(),
            Some(one),
            "intl-de track URL in HTML is read"
        );
        assert_eq!(
            read("IntlConflict").await.ok(),
            Some(None),
            "conflicting intl and canonical track URLs name nothing"
        );
        assert_eq!(
            read("Hop1Loc").await.ok().flatten().as_deref(),
            Some(one),
            "hop-1 3xx Location to open.spotify.com/track is read without fetching it"
        );
        assert_eq!(
            read("Hop1Intl").await.ok().flatten().as_deref(),
            Some(one),
            "hop-1 3xx Location to open.spotify.com/intl-de/track is read without fetching it"
        );
        assert_eq!(
            read("Hop1NonTrack").await.ok(),
            Some(None),
            "hop-1 3xx to a non-track URL stops without a second hop"
        );
        assert_eq!(
            read("Hop1NotFound").await.ok(),
            Some(None),
            "hop-1 404 maps to Ok(None)"
        );
        assert_eq!(
            read("Missing0").await.ok(),
            Some(None),
            "hop-0 404 maps to Ok(None)"
        );
        assert_eq!(
            read("Hop0Loc").await.ok().flatten().as_deref(),
            Some(one),
            "hop-0 3xx Location to open.spotify.com/track is read without fetching it"
        );
        assert_eq!(
            read("Hop0Intl").await.ok().flatten().as_deref(),
            Some(one),
            "hop-0 3xx Location to open.spotify.com/intl-de/track is read without fetching it"
        );
        assert_eq!(
            read("Hop0Album").await.ok(),
            Some(None),
            "non-track open.spotify.com redirect is ignored"
        );
        assert_eq!(
            read("Two1").await.ok(),
            Some(None),
            "two tracks name nothing"
        );
        assert_eq!(
            read("Album1").await.ok(),
            Some(None),
            "no track on the page"
        );
        for refused in ["Away1", "Cred1", "Http1", "Port1"] {
            assert_eq!(
                read(refused).await.ok(),
                Some(None),
                "unsafe hop {refused} is refused"
            );
        }
        let before_invalid = wire.sent().len();
        let too_long = "a".repeat(41);
        for invalid in ["", "a/b", "bad-code", too_long.as_str()] {
            assert_eq!(
                read(invalid).await.ok(),
                Some(None),
                "invalid code {invalid:?} is rejected"
            );
        }
        assert_eq!(
            wire.sent().len(),
            before_invalid,
            "invalid codes send no requests"
        );
        let sent = wire.sent();
        let track_hop = sent
            .iter()
            .find(|s| s.url.as_str() == "https://spotify.app.link/Track1?_p=x")
            .expect("public hop-0 followed to spotify.app.link");
        assert!(
            track_hop.public_only,
            "hop-1 inherits public_only from public hop-0 peer"
        );
        let intl_hop = sent
            .iter()
            .find(|s| s.url.as_str() == "https://spotify.app.link/Intl1")
            .expect("unmarked hop-0 followed to spotify.app.link");
        assert!(
            !intl_hop.public_only,
            "hop-1 stays non-public_only when hop-0 peer was not marked public"
        );
        assert!(
            sent.iter().all(|s| {
                s.url.host_str() != Some("spotify.app.link.example.test")
                    && s.url.host_str() != Some("open.spotify.com")
                    && s.url.path() != "/Loop"
                    && s.url.username().is_empty()
                    && (s.url.scheme() != "http" || s.url.host_str() == Some("fake"))
                    && s.url.port().is_none()
            }),
            "unsafe hops, second hops, and open.spotify.com were never fetched: {:?}",
            sent.iter().map(|s| s.url.as_str()).collect::<Vec<_>>()
        );
        assert!(matches!(
            read("Rate429").await,
            Err(ProviderError::RateLimited {
                provider: super::LINKS_SOURCE,
                ..
            })
        ));
        assert!(
            !providers
                .limiter(super::LINKS_SOURCE)
                .expect("spotify-links limiter")
                .cooling_for()
                .is_zero(),
            "429 rests spotify-links bucket"
        );
        assert!(
            providers
                .limiter(super::SOURCE)
                .expect("spotify limiter")
                .cooling_for()
                .is_zero(),
            "spotify-links 429 leaves spotify Web API bucket clear"
        );
    }
}
