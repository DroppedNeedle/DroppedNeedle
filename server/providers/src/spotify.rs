//! Spotify: the accounts host (the authorize page and the token grants)
//! and the Web API reads a playlist import makes.
//!
//! Every call sends through the executor on the `spotify` rate row, at the
//! priority the caller names. Spotify counts calls per app in a rolling
//! 30-second window and answers 429 with `Retry-After` past it; the
//! executor turns that wait into a cooldown on the row. The caller holds
//! the user's tokens and refreshes them: an expired token is
//! [`ProviderError::Unauthorized`]. The wire shapes are in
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
use crate::error::ProviderError;
use crate::executor::{
    Answer, Backoff, Executor, RedirectRule, Redirects, Request, Spec, Url, never_foreign,
    standard_classify,
};

pub mod models;

use models::{
    EntryPage, EntryTrack, PlaylistInfo, PlaylistPage, PlaylistVersion, Profile, SavedTrackPage,
    TokenAnswer, TokenRefusal,
};

/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "spotify";
/// Spotify Web API root.
pub const API_BASE: &str = "https://api.spotify.com/v1";
/// Spotify accounts origin: the authorize page and the token grants.
pub const ACCOUNTS_BASE: &str = "https://accounts.spotify.com";
/// Spotify's short-link origin (`spotify.link`), which song links follow.
pub const LINKS_BASE: &str = "https://spotify.link";
/// The one host a short link may send its reader on to.
const APP_LINK_HOST: &str = "spotify.app.link";
/// Largest short-link page read; the page is about 8 KiB.
const MAX_LINK_PAGE_BYTES: usize = 64 * 1024;
/// OAuth scopes the import asks for. `user-library-read` reads Liked
/// Songs.
pub const SCOPES: &str =
    "playlist-read-private playlist-read-collaborative user-read-private user-library-read";
/// The scope that reads Liked Songs.
pub const LIKED_SONGS_SCOPE: &str = "user-library-read";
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

/// A short link's one hop: to `spotify.app.link` over https on the default
/// port, or on the short link's own origin. Credentials are never followed.
static LINK_HOPS: RedirectRule = RedirectRule {
    max_hops: 1,
    next: link_hop,
    foreign: never_foreign,
};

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

/// The Spotify track a short link's page sends the browser to: the id of
/// every `https://open.spotify.com/track/` address on it, when they all
/// name the same 22-character id.
fn page_track(page: &[u8]) -> Option<String> {
    const TRACK: &str = "https://open.spotify.com/track/";
    let page = String::from_utf8_lossy(page);
    let mut ids = page.match_indices(TRACK).map(|(at, _)| {
        let id: String = page[at + TRACK.len()..]
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        (id.len() == 22).then_some(id)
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
            .finish_non_exhaustive()
    }
}

impl SpotifyClient {
    /// Calls through `executor` to the Web API at `api_base` and the short
    /// links at `links_base`, and through `accounts` to the accounts host
    /// at `accounts_base`.
    #[must_use]
    pub fn new(
        executor: Executor,
        accounts: Executor,
        api_base: &str,
        accounts_base: &str,
        links_base: &str,
    ) -> Self {
        Self {
            executor,
            accounts,
            api_base: parse_base(api_base, SOURCE),
            accounts_base: parse_base(accounts_base, SOURCE),
            links_base: parse_base(links_base, SOURCE),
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
    /// to, read from the page it answers with after at most one hop
    /// ([`LINK_HOPS`]); `None` when it leads nowhere else or to anything
    /// but one track. Nothing past that page is fetched.
    ///
    /// Checked on 2026-12-18: a short link answers a 307 to
    /// `spotify.app.link/{code}`, whose page sends the browser to
    /// `https://open.spotify.com/track/{id}`.
    ///
    /// # Errors
    ///
    /// The typed failure of the call.
    pub async fn short_link(
        &self,
        code: &str,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        let base = self
            .links_base
            .as_ref()
            .ok_or_else(|| unusable_base(SOURCE))?;
        let request = Request::get(base, &[code], &[])
            .map_err(|_| unusable_base(SOURCE))?
            .max_body(MAX_LINK_PAGE_BYTES)
            .redirects(Redirects::Follow(&LINK_HOPS));
        match self.executor.send(request, priority).await {
            Ok(reply) => Ok(page_track(reply.bytes())),
            Err(ProviderError::NotFound { .. } | ProviderError::Redirect { .. }) => Ok(None),
            Err(error) => Err(error),
        }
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
        for (code, to) in [
            ("Track1", "https://spotify.app.link/Track1?_p=x"),
            ("Two1", "https://spotify.app.link/Two1"),
            ("Away1", "https://spotify.app.link.example.test/Away1"),
        ] {
            wire.answer(
                &format!("http://fake/links/{code}"),
                307,
                &[("location", to)],
                Vec::new(),
            );
        }
        let one = "1a2B3c4D5e6F7g8H9i0JkL";
        wire.answer(
            "https://spotify.app.link/Track1",
            200,
            &[],
            page(&[one, one]),
        );
        wire.answer(
            "https://spotify.app.link/Two1",
            200,
            &[],
            page(&[one, "2a2B3c4D5e6F7g8H9i0JkL"]),
        );
        wire.answer(
            "http://fake/links/Album1",
            200,
            &[],
            "https://open.spotify.com/album/x",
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
            read("Two1").await.ok(),
            Some(None),
            "two tracks name nothing"
        );
        assert_eq!(
            read("Album1").await.ok(),
            Some(None),
            "no track on the page"
        );
        assert_eq!(
            read("Away1").await.ok(),
            Some(None),
            "a foreign hop is refused"
        );
        assert!(
            wire.sent()
                .iter()
                .all(|sent| sent.url.host_str() != Some("spotify.app.link.example.test")),
            "the foreign hop was not fetched"
        );
    }
}
