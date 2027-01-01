//! Native `/api/v3` import + health handlers and the router constructor.
//!
//! Handlers are thin: extract the caller, call one service, render the
//! shape. Status mapping lives in [`ImportsError`](super::error::ImportsError)'s
//! one mapping onto `ApiError`; query strings parse through [`ValidQuery`] and
//! bodies through [`ValidJson`] so malformed input stays inside the shared
//! envelope. [`routes`] mounts every handler in the group of its caller
//! extractor, so those routes 401 anonymously, and the Spotify OAuth
//! callback in the public group (bound to the starting browser by an
//! `HttpOnly` state cookie checked before any SQLite read). It exchanges
//! the code with the redirect URI stored next to the state at authorize
//! time.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, ORIGIN, PRAGMA},
    },
    response::{IntoResponse, Redirect, Response},
};
use droppedneedle_auth::routes::native::PeerAddr;
use droppedneedle_auth::session::{
    cookies::{self, SecureMark},
    cors,
    middleware::effective_origin,
    origin::named_origin,
    stated::StatedAddresses,
};
use droppedneedle_auth::{Admin, User};
use droppedneedle_catalog::collections::SPOTIFY_LIKED_SOURCE_REF;
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::jobs::queue::JobError;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::runtime_config::origin::Origin;
use serde::Deserialize;
use utoipa::IntoParams;

use super::error::ImportsError;
use super::health::DeemixStatusResponse;
use super::jobs::{ImportState, SpotifyImports};
use super::lidarr::{LIDARR_NOT_CONNECTED, LidarrClient, LidarrImportService, ServiceError};
use super::models::{
    LidarrArtistListResponse, LidarrConnectionSettings, LidarrImportRequest, LidarrImportResponse,
    LidarrTestResponse, SlskdStatusResponse, SpotifyAuthUrlResponse, SpotifyImportRequest,
    SpotifyImportResponse, SpotifyLink, SpotifyPlaylistListResponse, SpotifyRedirectUri,
    SpotifyScopeAccess, SpotifySettings, UsenetStatusResponse,
};
use super::spotify::{ImportFailure, SpotifyImportService};
use super::spotify_albums::AlbumResolver;
use super::spotify_client::{SpotifyClient, SpotifyError, now_unix_secs};
use super::spotify_oauth::{
    CookieSlot, PendingAuth, SPOTIFY_CALLBACK_PATH, STATE_TTL_SECS, SpotifyConnection,
    format_binding_cookie, mint_oauth_token, redirect_uri, spotify_state_cookie_path,
    state_storage_key, verify_binding_cookie,
};
use super::spotify_store::{
    CollectionsPlaylistBridge, SpotifyAlbumOverrides, SqliteSpotifyLinks, SqliteSpotifyStates,
};
use super::{FOLLOWED_ARTISTS_REF, LIKED_SONGS_NAME, LIKED_SONGS_REF, SAVED_ALBUMS_REF};
use crate::client_error::ClientError;
use crate::follows::Follows;
use crate::probes::LiveProbes;
use crate::requests::error::RequestsError;
use crate::settings::{ConfigLidarrSettings, ConfigSpotifySettings, settings_failed};
use crate::spotify_sync::store::SyncStore;

/// Every dependency the imports routes need, injected by constructor.
#[derive(Clone)]
pub struct ImportsDeps {
    /// Read-only Lidarr client (the two sanctioned GETs).
    pub lidarr: LidarrClient,
    /// Lidarr connection settings.
    pub lidarr_settings: Arc<ConfigLidarrSettings>,
    /// The follows the import writes.
    pub follows: Follows,
    /// Spotify API client over injected bases.
    pub spotify: SpotifyClient,
    /// Spotify app settings.
    pub spotify_settings: Arc<ConfigSpotifySettings>,
    /// Single-use OAuth states.
    pub spotify_states: Arc<SqliteSpotifyStates>,
    /// Per-user Spotify links.
    pub spotify_links: Arc<SqliteSpotifyLinks>,
    /// Imported playlists (`spotify:{id}` refs) and their rows.
    pub spotify_playlists: Arc<CollectionsPlaylistBridge>,
    /// Finds each imported album's MusicBrainz release group.
    pub resolver: Arc<AlbumResolver>,
    /// Per-user manual Spotify album matches.
    pub spotify_album_overrides: SpotifyAlbumOverrides,
    /// Queues Spotify imports on the jobs table and reads their state.
    pub spotify_imports: SpotifyImports,
    /// The sync rows: an import of a synced playlist queues its sync pass
    /// instead, and a reconnect wakes the syncs a missing link held.
    pub syncs: SyncStore,
    /// Probes behind the download client status reads.
    pub probes: Arc<LiveProbes>,
    /// Deployment base path (between origin and callback, exactly once).
    pub base_path: String,
    /// Reverse proxies whose forwarded headers name this server's address.
    pub trusted_proxies: TrustedProxies,
    /// Admin-stated public addresses, so HTTPS sign-in behind an unlisted proxy
    /// still marks the Spotify binding cookie `Secure`.
    pub stated: StatedAddresses,
}

impl ImportsDeps {
    /// Lidarr import service over the wired stores.
    fn lidarr_service(&self) -> LidarrImportService {
        LidarrImportService::new(
            self.lidarr.clone(),
            self.lidarr_settings.clone(),
            self.follows.clone(),
        )
    }

    /// Spotify import service over the wired stores.
    fn spotify_service(&self) -> SpotifyImportService {
        SpotifyImportService::new(
            self.spotify.clone(),
            self.spotify_settings.clone(),
            self.spotify_links.clone(),
            self.spotify_playlists.clone(),
            self.resolver.clone(),
            self.syncs.clone(),
            self.spotify_album_overrides.clone(),
        )
    }
}

/// The imports, health and Spotify routes, in the group of each handler's
/// caller extractor. The Spotify OAuth callback is public: it is
/// state-token identified.
pub fn routes() -> Routes<ImportsDeps> {
    Routes::new()
        .admin(routes!(get_lidarr_config, put_lidarr_config))
        .admin(routes!(test_lidarr))
        .admin(routes!(list_lidarr_artists))
        .admin(routes!(import_lidarr))
        .admin(routes!(get_spotify_settings, put_spotify_settings))
        .admin(routes!(get_spotify_redirect_uri))
        .user(routes!(get_spotify_auth_url))
        .public(routes!(spotify_callback))
        .user(routes!(list_spotify_playlists))
        .user(routes!(import_spotify_playlist))
        .user(routes!(import_liked_songs))
        .user(routes!(import_saved_albums))
        .user(routes!(import_followed_artists))
        .user(routes!(get_spotify_link))
        .user(routes!(disconnect_spotify))
        .user(routes!(get_slskd_status))
        .admin(routes!(get_sabnzbd_status))
        .admin(routes!(get_nzbget_status))
        .admin(routes!(get_deemix_status))
}

/// Map a Lidarr service failure to the wire. Upstream detail reaches the
/// log only.
fn lidarr_failed(error: ServiceError) -> ImportsError {
    match error {
        ServiceError::Settings(error) => settings_failed(error),
        ServiceError::NotConnected => ImportsError::NotConfigured {
            message: LIDARR_NOT_CONNECTED.to_owned(),
        },
        ServiceError::Lidarr(
            error @ (ClientError::Auth { .. }
            | ClientError::NotFound { .. }
            | ClientError::BadRequest { .. }
            | ClientError::Redirected { .. }),
        ) => {
            tracing::warn!(%error, "lidarr import refused");
            ImportsError::LidarrMisconfigured {
                message: lidarr_message(&error),
            }
        }
        ServiceError::Lidarr(error) => ImportsError::Unavailable {
            cause: format!("lidarr import failed: {error}"),
        },
        ServiceError::Follows(RequestsError::Busy { operation }) => ImportsError::Busy {
            cause: format!("lidarr import follows: {operation}"),
        },
        ServiceError::Follows(cause) => ImportsError::internal(&format_args!(
            "lidarr import follow write failed: {cause:?}"
        )),
    }
}

/// What a person reads when a Lidarr call failed: one fixed sentence per
/// kind of failure, never the URL, the key or Lidarr's own words.
fn lidarr_message(error: &ClientError) -> String {
    match error {
        ClientError::Auth { .. } => "Lidarr rejected the API key. Check Settings -> General -> Security -> API Key in Lidarr.".to_owned(),
        ClientError::NotFound { .. } => {
            "Lidarr's API isn't at that address. Check the URL and any URL Base.".to_owned()
        }
        ClientError::BadRequest { .. } => {
            "Lidarr refused the request. Check that the URL points at Lidarr.".to_owned()
        }
        ClientError::Redirected { .. } => error.to_string(),
        ClientError::RateLimited { .. } => {
            "Lidarr is limiting requests. Try again in a minute.".to_owned()
        }
        ClientError::Decode { .. } => {
            "That address didn't answer as Lidarr does. Check the URL and any URL Base.".to_owned()
        }
        ClientError::Unavailable { .. } | ClientError::PeerOffline { .. } => {
            "Couldn't reach Lidarr. Check the URL and that Lidarr is running.".to_owned()
        }
    }
}

/// Masked Lidarr connection settings.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/lidarr-import/config",
    responses((status = 200, description = "Masked Lidarr settings", body = LidarrConnectionSettings)))]
pub async fn get_lidarr_config(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Result<Json<LidarrConnectionSettings>, ApiError> {
    let settings = deps.lidarr_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// Save the Lidarr connection. A masked key preserves the stored one.
#[utoipa::path(put, tag = "imports", path = "/api/v3/acquire/lidarr-import/config",
    request_body = LidarrConnectionSettings,
    responses((status = 200, description = "Saved Lidarr settings", body = LidarrConnectionSettings)))]
pub async fn put_lidarr_config(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<LidarrConnectionSettings>,
) -> Result<Json<LidarrConnectionSettings>, ApiError> {
    deps.lidarr_settings.save(&body).await?;
    let settings = deps.lidarr_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// Test submitted Lidarr credentials against `system/status`: the
/// submitted url/key are probed so Test works before the first
/// save, a masked key resolves to the stored one, and reachable/bad-key
/// verdicts travel in the body, never as a leaked 5xx, never echoing the
/// URL or host.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/lidarr-import/test",
    request_body = LidarrConnectionSettings,
    responses((status = 200, description = "Lidarr probe verdict", body = LidarrTestResponse)))]
pub async fn test_lidarr(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<
        droppedneedle_kernel::runtime_config::Masked<LidarrConnectionSettings>,
    >,
) -> Result<Json<LidarrTestResponse>, ApiError> {
    let resolved = deps.lidarr_settings.unmask(body)?;
    let verdict = match deps
        .lidarr
        .system_status(&resolved.url, resolved.api_key.expose())
        .await
    {
        Err(error) => {
            tracing::warn!(%error, "lidarr test probe failed");
            Json(LidarrTestResponse {
                valid: false,
                version: None,
                message: lidarr_message(&error),
            })
        }
        Ok(status) => Json(LidarrTestResponse {
            valid: true,
            version: if status.version.is_empty() {
                None
            } else {
                Some(status.version.clone())
            },
            message: if status.version.is_empty() {
                "Connected".to_owned()
            } else {
                format!("Connected - Lidarr v{}", status.version)
            },
        }),
    };
    Ok(verdict)
}

/// Monitored Lidarr artists annotated for the caller.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/lidarr-import/artists",
    responses(
        (status = 200, description = "Import candidates", body = LidarrArtistListResponse),
        (status = 409, description = "Lidarr refused the key or the request, or is not at that address (LIDARR_MISCONFIGURED)"),
    ))]
pub async fn list_lidarr_artists(
    State(deps): State<ImportsDeps>,
    admin: Admin,
) -> Result<Json<LidarrArtistListResponse>, ApiError> {
    let artists = deps
        .lidarr_service()
        .list_candidates(admin.user_id())
        .await
        .map_err(lidarr_failed)?;
    Ok(Json(artists))
}

/// Import selected Lidarr artists into the caller's follows.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/lidarr-import/import",
    request_body = LidarrImportRequest,
    responses(
        (status = 200, description = "Import summary", body = LidarrImportResponse),
        (status = 409, description = "Lidarr refused the key or the request, or is not at that address (LIDARR_MISCONFIGURED)"),
    ))]
pub async fn import_lidarr(
    State(deps): State<ImportsDeps>,
    admin: Admin,
    ValidJson(body): ValidJson<LidarrImportRequest>,
) -> Result<Json<LidarrImportResponse>, ApiError> {
    let summary = deps
        .lidarr_service()
        .import_artists(admin.user_id(), &body.selected_mbids)
        .await
        .map_err(lidarr_failed)?;
    Ok(Json(summary))
}

/// Masked Spotify app settings.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/settings",
    responses((status = 200, description = "Masked Spotify settings", body = SpotifySettings)))]
pub async fn get_spotify_settings(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Result<Json<SpotifySettings>, ApiError> {
    let settings = deps.spotify_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// Save the Spotify app settings. A masked secret preserves the stored
/// one; a non-absolute redirect origin is a 400.
#[utoipa::path(put, tag = "imports", path = "/api/v3/acquire/spotify/settings",
    request_body = SpotifySettings,
    responses((status = 200, description = "Saved Spotify settings", body = SpotifySettings)))]
pub async fn put_spotify_settings(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<SpotifySettings>,
) -> Result<Json<SpotifySettings>, ApiError> {
    deps.spotify_settings.save(&body).await?;
    let settings = deps.spotify_settings.get().map_err(settings_failed)?;
    Ok(Json(settings))
}

/// The computed OAuth redirect URI, for the admin to register.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/redirect-uri",
    responses(
        (status = 200, description = "OAuth redirect URI", body = SpotifyRedirectUri),
        (status = 400, description = "No Redirect Origin is set and the request names no address to build one from"),
    ))]
pub async fn get_spotify_redirect_uri(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
    request: Request,
) -> Result<Json<SpotifyRedirectUri>, ApiError> {
    Ok(Json(SpotifyRedirectUri {
        redirect_uri: callback_uri(&deps, &request)?,
    }))
}

/// What a caller reads when the callback address cannot be built.
const NO_CALLBACK_ADDRESS: &str = "DroppedNeedle could not work out its own address for the \
     Spotify link. An admin needs to fill in Redirect address under Settings > Services, Spotify.";

/// The redirect URI this server sends Spotify. Without a configured origin
/// it is built on the address the session origin check works out for this
/// request, so forwarded headers count only from a trusted proxy. A request
/// that names no address is refused instead of guessed at.
fn callback_uri(deps: &ImportsDeps, request: &Request) -> Result<String, ImportsError> {
    let configured = deps
        .spotify_settings
        .get_raw()
        .map_err(settings_failed)?
        .spotify_redirect_origin;
    let base = if configured.trim().is_empty() {
        effective_origin(request, &deps.trusted_proxies)
            .map(|origin| origin.serialized())
            .ok_or_else(|| ImportsError::InvalidInput {
                message: NO_CALLBACK_ADDRESS.to_owned(),
            })?
    } else {
        String::new()
    };
    Ok(redirect_uri(
        SPOTIFY_CALLBACK_PATH,
        &configured,
        &base,
        &deps.base_path,
    ))
}

/// Authorize URL for the caller's Spotify link flow. Requires the admin
/// app to be enabled and complete, and binds the state to this browser with
/// an `HttpOnly` cookie.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/auth/url",
    responses(
        (status = 200, description = "Authorize URL", body = SpotifyAuthUrlResponse),
        (status = 400, description = "Spotify is not set up, no Redirect Origin is set and the request names no address to build one from, or the browser address does not match the configured Redirect Origin"),
    ))]
pub async fn get_spotify_auth_url(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    peer: PeerAddr,
    request: Request,
) -> Result<Response, ApiError> {
    let uri = callback_uri(&deps, &request)?;
    let scheme = request.uri().scheme_str().unwrap_or("http");
    let secure = cookies::secure_for_sign_in(
        scheme,
        request.headers(),
        deps.trusted_proxies.is_trusted(peer.0),
        &deps.stated,
    );
    check_cookie_jar_preflight(&deps, &request, &uri, secure)?;
    let state = mint_oauth_token().map_err(|cause| ImportsError::internal(&cause))?;
    let nonce = mint_oauth_token().map_err(|cause| ImportsError::internal(&cause))?;
    let body = deps.spotify_service().auth_url(&uri, &state)?;
    let slot = CookieSlot::from_secure(secure.is_secure());
    let binding_key = state_storage_key(slot, &state, &nonce);
    let pending = PendingAuth {
        user_id: principal.user_id().to_owned(),
        redirect_uri: uri,
    };
    deps.spotify_states
        .store_state(&binding_key, &pending)
        .await
        .map_err(|cause| ImportsError::internal(&cause))?;
    let mut response = Json(body).into_response();
    let cookie_value = format_binding_cookie(&state, &nonce);
    let cookie_path = spotify_state_cookie_path(&deps.base_path);
    for value in
        cookies::SPOTIFY_STATE_COOKIE.set(&cookie_value, &cookie_path, STATE_TTL_SECS, secure)
    {
        cookies::push_set_cookie(response.headers_mut(), &value);
    }
    insert_no_store(response.headers_mut());
    Ok(response)
}

/// Verify that the browser's cookie jar for this `POST /auth/url` request will
/// carry `SPOTIFY_STATE_COOKIE` back to `callback_uri`. Runs only when a
/// browser `Origin` or `Referer` header is present so headless Bearer callers
/// stay unaffected.
fn check_cookie_jar_preflight(
    deps: &ImportsDeps,
    request: &Request,
    callback_uri: &str,
    secure: SecureMark,
) -> Result<(), ImportsError> {
    let raw_origin = request
        .headers()
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cookie_jar_origin =
        if cfg!(debug_assertions) && raw_origin.is_some_and(cors::is_debug_origin) {
            effective_origin(request, &deps.trusted_proxies)
        } else {
            named_origin(request.headers())
        };
    let Some(jar) = cookie_jar_origin else {
        return Ok(());
    };
    let Some(cb) = Origin::from_url(callback_uri) else {
        return Err(ImportsError::InvalidInput {
            message: NO_CALLBACK_ADDRESS.to_owned(),
        });
    };
    if !jar.same_host(&cb) {
        return Err(ImportsError::InvalidInput {
            message:
                "Open DroppedNeedle at the configured Spotify redirect address to connect Spotify."
                    .to_owned(),
        });
    }
    if secure.is_secure() && !cb.is_https() {
        return Err(ImportsError::InvalidInput {
            message: "The configured Spotify redirect address uses http:// while you are connected over https://. Update Redirect address under Settings > Services, Spotify."
                .to_owned(),
        });
    }
    Ok(())
}

/// Stamp `Cache-Control: no-store` and `Pragma: no-cache` on OAuth start and
/// redirect responses.
fn insert_no_store(headers: &mut HeaderMap) {
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
}

/// Single exit point for every Spotify callback redirect: normalizes
/// `base_path`, preserves `307 Temporary Redirect`, adds `no-store` /
/// `no-cache`, and clears both cookie names only when requested.
fn spotify_redirect(base_path: &str, suffix: &str, clear_cookie: bool) -> Response {
    let location = format!("{}{suffix}", base_path.trim_end_matches('/'));
    let mut response = Redirect::temporary(&location).into_response();
    insert_no_store(response.headers_mut());
    if clear_cookie {
        let path = spotify_state_cookie_path(base_path);
        for value in cookies::SPOTIFY_STATE_COOKIE.clear(&path) {
            cookies::push_set_cookie(response.headers_mut(), &value);
        }
    }
    response
}

/// OAuth callback query (`code`, `state`, `error`, all optional).
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SpotifyCallbackQuery {
    /// Authorization code from Spotify.
    pub code: Option<String>,
    /// Round-tripped state token.
    pub state: Option<String>,
    /// Provider-side error, when the user declined.
    pub error: Option<String>,
}

/// Spotify OAuth callback. Browser-bound via `SPOTIFY_STATE_COOKIE`, so it
/// sits outside the session gate and every outcome redirects to the profile
/// page with `spotify=connected` or `spotify=error` and an optional `reason`.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/auth/callback",
    params(SpotifyCallbackQuery),
    responses((status = 307, description = "Redirect to the profile page")))]
pub async fn spotify_callback(
    State(deps): State<ImportsDeps>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<SpotifyCallbackQuery>,
) -> Response {
    finish_spotify_link(&deps, &headers, query).await
}

/// Verify the browser-binding cookie before touching SQLite, consume the
/// slot-bound state, exchange the code with the redirect URI stored at
/// authorize time (Spotify rejects any other), read the Spotify profile,
/// and store the link.
async fn finish_spotify_link(
    deps: &ImportsDeps,
    headers: &HeaderMap,
    query: SpotifyCallbackQuery,
) -> Response {
    let raw_cookie = cookies::SPOTIFY_STATE_COOKIE.read_marked(headers);
    if query.error.is_some() {
        let Some((cookie, is_secure)) = raw_cookie else {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", false);
        };
        let Some(state) = query.state.as_deref() else {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
        };
        let Some(nonce) = verify_binding_cookie(&cookie, state) else {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", false);
        };
        let binding_key = state_storage_key(CookieSlot::from_secure(is_secure), state, nonce);
        if let Err(cause) = deps.spotify_states.consume_state(&binding_key).await {
            tracing::warn!(%cause, "spotify state cleanup after provider error failed");
        }
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
    }
    let (Some(code), Some(state)) = (query.code.as_deref(), query.state.as_deref()) else {
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", false);
    };
    let Some((cookie, is_secure)) = raw_cookie else {
        return spotify_redirect(
            &deps.base_path,
            "/profile?spotify=error&reason=state",
            false,
        );
    };
    let Some(nonce) = verify_binding_cookie(&cookie, state) else {
        return spotify_redirect(
            &deps.base_path,
            "/profile?spotify=error&reason=state",
            false,
        );
    };
    let binding_key = state_storage_key(CookieSlot::from_secure(is_secure), state, nonce);
    let pending = match deps.spotify_states.consume_state(&binding_key).await {
        Ok(Some(pending)) => pending,
        Ok(None) => {
            return spotify_redirect(&deps.base_path, "/profile?spotify=error&reason=state", true);
        }
        Err(cause) => {
            tracing::error!(%cause, "spotify state lookup failed");
            return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
        }
    };
    // The settings read logs a section that does not read.
    let Ok(raw) = deps.spotify_settings.get_raw() else {
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
    };
    let grant = match deps
        .spotify
        .exchange_code(
            &raw.client_id,
            raw.client_secret.expose(),
            code,
            &pending.redirect_uri,
        )
        .await
    {
        Ok(grant) => grant,
        Err(cause) => {
            tracing::warn!(?cause, "spotify token exchange failed");
            return spotify_redirect(&deps.base_path, "/profile?spotify=error&reason=token", true);
        }
    };
    let me = match deps.spotify.profile(&grant.access_token).await {
        Ok(me) => me,
        Err(cause) => {
            tracing::warn!(?cause, "spotify callback /me failed");
            return spotify_redirect(
                &deps.base_path,
                "/profile?spotify=error&reason=network",
                true,
            );
        }
    };
    let (username, spotify_user_id) = match me {
        Some(me) => (me.display_name.unwrap_or_else(|| me.id.clone()), me.id),
        None => ("Spotify".to_owned(), String::new()),
    };
    // Spotify gives every scope asked for or none, so a code grant that
    // names none was granted the list asked for.
    let link = SpotifyConnection {
        access_token: grant.access_token,
        refresh_token: grant.refresh_token.unwrap_or_default(),
        expires_at_unix: now_unix_secs(deps.spotify_links.clock().as_ref()) + grant.expires_in_secs,
        username,
        spotify_user_id,
        scopes: grant
            .scope
            .unwrap_or_else(|| droppedneedle_providers::spotify::SCOPES.to_owned()),
    };
    if let Err(cause) = deps.spotify_links.upsert(&pending.user_id, &link).await {
        tracing::error!(%cause, "spotify link write failed");
        return spotify_redirect(&deps.base_path, "/profile?spotify=error", true);
    }
    // Best effort: a sync held for want of a link runs at its next due
    // check anyway.
    if let Err(error) = deps
        .syncs
        .wake_unlinked(
            &pending.user_id,
            crate::spotify_sync::models::SyncSource::Spotify,
        )
        .await
    {
        tracing::warn!(%error, "spotify syncs not woken after a reconnect");
    }
    spotify_redirect(&deps.base_path, "/profile?spotify=connected", true)
}

/// Unlink the caller's Spotify account.
/// Idempotent: no link reads as done too.
#[utoipa::path(delete, tag = "imports", path = "/api/v3/me/connections/spotify",
    responses(
        (status = 204, description = "Unlinked"),
        (status = 401, description = "Not authenticated"),
    ))]
pub async fn disconnect_spotify(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<StatusCode, ApiError> {
    let removed = deps
        .spotify_links
        .remove(principal.user_id())
        .await
        .map_err(|cause| ImportsError::internal(&cause))?;
    if removed {
        tracing::info!(user_id = %principal.user_id(), "spotify link removed");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The caller's owned Spotify playlists. Unlinked reads as a 400,
/// upstream permission/missing refusals as 403/404, and other upstream
/// failures as a 502.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/playlists",
    responses(
        (status = 200, description = "Owned playlists", body = SpotifyPlaylistListResponse),
        (status = 403, description = "Spotify refused access"),
        (status = 404, description = "Spotify resource not found"),
        (status = 503, description = "Spotify is rate limiting this server")
    ))]
pub async fn list_spotify_playlists(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<Json<SpotifyPlaylistListResponse>, ApiError> {
    let mut playlists = deps
        .spotify_service()
        .list_playlists(principal.user_id())
        .await
        .map_err(|error| match error {
            ImportFailure::Settings(error) => settings_failed(error),
            ImportFailure::Spotify(error) => spotify_failed(error),
            ImportFailure::MusicBrainz(error) => ImportsError::internal(&error),
        })?;
    let synced = deps
        .syncs
        .synced_sources(principal.user_id())
        .await
        .map_err(|error| ImportsError::internal(&error))?;
    for playlist in &mut playlists.playlists {
        playlist.synced = synced.contains(&format!("spotify:{}", playlist.id));
    }
    playlists.liked_songs.synced = synced.contains(SPOTIFY_LIKED_SOURCE_REF);
    let state_err = |error: droppedneedle_kernel::db::DbError| match error {
        droppedneedle_kernel::db::DbError::Busy { .. } => ImportsError::Busy {
            cause: error.to_string(),
        },
        other => ImportsError::internal(&other),
    };
    match deps
        .spotify_imports
        .state(principal.user_id(), SAVED_ALBUMS_REF)
        .await
        .map_err(state_err)?
    {
        Some(ImportState::Running) => playlists.saved_albums.importing = true,
        Some(ImportState::Error { reason }) => playlists.saved_albums.failure = Some(reason),
        Some(ImportState::Done) | None => {}
    }
    match deps
        .spotify_imports
        .state(principal.user_id(), FOLLOWED_ARTISTS_REF)
        .await
        .map_err(state_err)?
    {
        Some(ImportState::Running) => playlists.followed_artists.importing = true,
        Some(ImportState::Error { reason }) => playlists.followed_artists.failure = Some(reason),
        Some(ImportState::Done) | None => {}
    }
    Ok(Json(playlists))
}

/// Map a Spotify service failure to the wire (400 not-linked, 403
/// forbidden, 404 not found, 502 upstream); store failures are server
/// faults.
fn spotify_failed(error: SpotifyError) -> ImportsError {
    match error {
        SpotifyError::NotLinked => ImportsError::NotConfigured {
            message: "Spotify account not linked".to_owned(),
        },
        SpotifyError::Unavailable(detail) => ImportsError::Unavailable {
            cause: format!("spotify playlist list failed: {detail}"),
        },
        SpotifyError::Forbidden => ImportsError::Forbidden {
            message: "Spotify refused access to this playlist or account data. Reconnect Spotify in Profile > Linked accounts if permissions changed.".to_owned(),
        },
        SpotifyError::NotFound => ImportsError::NotFound,
        SpotifyError::RateLimited { retry_after } => ImportsError::SpotifyPaced { retry_after },
        SpotifyError::Store(cause) => ImportsError::internal(&cause),
        SpotifyError::Busy => ImportsError::Busy {
            cause: "spotify store busy".to_owned(),
        },
    }
}

/// Map a jobs table failure to the wire, keeping busy a 503.
fn job_failed(error: JobError) -> ImportsError {
    if error.is_busy() {
        ImportsError::Busy {
            cause: error.to_string(),
        }
    } else {
        ImportsError::internal(&error)
    }
}

/// Longest Spotify playlist id an import accepts. Spotify's are 22
/// characters; the bound keeps the job key within what the jobs table
/// holds.
const MAX_SPOTIFY_ID: usize = 64;

/// Start a Spotify playlist import: ensure the internal record, queue the
/// import job unless one for this playlist is already queued or running,
/// and answer the id at once.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/playlists/{id}/import",
    params(("id" = String, Path, description = "Spotify playlist id")),
    request_body = SpotifyImportRequest,
    responses((status = 200, description = "Import acknowledgement", body = SpotifyImportResponse)))]
pub async fn import_spotify_playlist(
    State(deps): State<ImportsDeps>,
    User(principal): User,
    Path(id): Path<String>,
    ValidJson(body): ValidJson<SpotifyImportRequest>,
) -> Result<Json<SpotifyImportResponse>, ApiError> {
    if id.trim().is_empty()
        || id.chars().count() > MAX_SPOTIFY_ID
        || [LIKED_SONGS_REF, SAVED_ALBUMS_REF, FOLLOWED_ARTISTS_REF].contains(&id.as_str())
    {
        return Err(ImportsError::InvalidInput {
            message: "Spotify playlist id is not valid".to_owned(),
        }
        .into());
    }
    // The import needs the Spotify app settings: while they do not read it
    // is refused here rather than queued.
    deps.spotify_settings.get_raw().map_err(settings_failed)?;
    let playlist_id = deps
        .spotify_service()
        .ensure_playlist_record(principal.user_id(), &id, &body.name)
        .await
        .map_err(spotify_failed)?;
    // A synced playlist is never replaced: importing it again queues its
    // sync pass, which adds what is new.
    if deps.syncs.wake(&playlist_id).await.map_err(job_failed)? {
        return Ok(Json(SpotifyImportResponse { playlist_id }));
    }
    deps.spotify_imports
        .start(principal.user_id(), &id, &playlist_id)
        .await
        .map_err(job_failed)?;
    Ok(Json(SpotifyImportResponse { playlist_id }))
}

/// Import the caller's Liked Songs as a playlist named "Liked Songs":
/// ensure the record, queue the import unless one is queued or running,
/// and answer the id at once. A link made before Liked Songs could be read
/// is refused until the caller reconnects.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/liked-songs/import",
    responses(
        (status = 200, description = "Import acknowledgement", body = SpotifyImportResponse),
        (status = 400, description = "Spotify is not linked (IMPORT_NOT_CONFIGURED)"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "The link cannot read Liked Songs (SPOTIFY_RECONNECT_NEEDED)"),
    ))]
pub async fn import_liked_songs(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<Json<SpotifyImportResponse>, ApiError> {
    deps.spotify_settings.get_raw().map_err(settings_failed)?;
    let link = deps
        .spotify_links
        .get(principal.user_id())
        .await
        .map_err(spotify_failed)?
        .ok_or_else(|| spotify_failed(SpotifyError::NotLinked))?;
    if !link.reads_liked_songs() {
        return Err(ImportsError::ReconnectNeeded.into());
    }
    let playlist_id = deps
        .spotify_service()
        .ensure_playlist_record(principal.user_id(), LIKED_SONGS_REF, LIKED_SONGS_NAME)
        .await
        .map_err(spotify_failed)?;
    if deps.syncs.wake(&playlist_id).await.map_err(job_failed)? {
        return Ok(Json(SpotifyImportResponse { playlist_id }));
    }
    deps.spotify_imports
        .start(principal.user_id(), LIKED_SONGS_REF, &playlist_id)
        .await
        .map_err(job_failed)?;
    Ok(Json(SpotifyImportResponse { playlist_id }))
}

/// Import the caller's saved albums: queue the import unless one is
/// queued or running, and answer at once. The import favorites the albums
/// the library has and asks for the others it can prove, then tells the
/// caller's open tabs what it did (`saved_albums_imported`). A link made
/// before saved albums could be read is refused until the caller
/// reconnects.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/saved-albums/import",
    responses(
        (status = 202, description = "Import queued"),
        (status = 400, description = "Spotify is not linked (IMPORT_NOT_CONFIGURED)"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "The link cannot read saved albums (SPOTIFY_RECONNECT_NEEDED)"),
    ))]
pub async fn import_saved_albums(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<StatusCode, ApiError> {
    deps.spotify_settings.get_raw().map_err(settings_failed)?;
    let link = deps
        .spotify_links
        .get(principal.user_id())
        .await
        .map_err(spotify_failed)?
        .ok_or_else(|| spotify_failed(SpotifyError::NotLinked))?;
    if !link.reads_liked_songs() {
        return Err(ImportsError::ReconnectNeeded.into());
    }
    deps.spotify_imports
        .start(principal.user_id(), SAVED_ALBUMS_REF, "")
        .await
        .map_err(job_failed)?;
    Ok(StatusCode::ACCEPTED)
}

/// Follow the artists the caller follows on Spotify: queue the import
/// unless one is queued or running, and answer at once. The import follows
/// each artist MusicBrainz links to its Spotify page, with auto-download
/// off, then tells the caller's open tabs what it did
/// (`followed_artists_imported`). A link made before followed artists
/// could be read is refused until the caller reconnects.
#[utoipa::path(post, tag = "imports", path = "/api/v3/acquire/spotify/followed-artists/import",
    responses(
        (status = 202, description = "Import queued"),
        (status = 400, description = "Spotify is not linked (IMPORT_NOT_CONFIGURED)"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "The link cannot read followed artists (SPOTIFY_RECONNECT_NEEDED)"),
    ))]
pub async fn import_followed_artists(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<StatusCode, ApiError> {
    deps.spotify_settings.get_raw().map_err(settings_failed)?;
    let link = deps
        .spotify_links
        .get(principal.user_id())
        .await
        .map_err(spotify_failed)?
        .ok_or_else(|| spotify_failed(SpotifyError::NotLinked))?;
    if !link.reads_followed_artists() {
        return Err(ImportsError::ReconnectNeeded.into());
    }
    deps.spotify_imports
        .start(principal.user_id(), FOLLOWED_ARTISTS_REF, "")
        .await
        .map_err(job_failed)?;
    Ok(StatusCode::ACCEPTED)
}

/// The caller's own Spotify link: whether there is one, and whether it may
/// read Liked Songs. Asks Spotify nothing.
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/spotify/link",
    responses(
        (status = 200, description = "The caller's link", body = SpotifyLink),
        (status = 401, description = "Not authenticated"),
    ))]
pub async fn get_spotify_link(
    State(deps): State<ImportsDeps>,
    User(principal): User,
) -> Result<Json<SpotifyLink>, ApiError> {
    let link = deps
        .spotify_links
        .get(principal.user_id())
        .await
        .map_err(spotify_failed)?;
    Ok(Json(match link {
        Some(link) => SpotifyLink {
            linked: true,
            liked_songs: Some(SpotifyScopeAccess::from_ready(link.reads_liked_songs())),
            followed_artists: Some(SpotifyScopeAccess::from_ready(
                link.reads_followed_artists(),
            )),
            username: Some(link.username),
        },
        None => SpotifyLink {
            linked: false,
            username: None,
            liked_songs: None,
            followed_artists: None,
        },
    }))
}

/// Live slskd client status (any signed-in user may read it).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/slskd/status",
    responses((status = 200, description = "slskd status", body = SlskdStatusResponse)))]
pub async fn get_slskd_status(
    State(deps): State<ImportsDeps>,
    _user: User,
) -> Json<SlskdStatusResponse> {
    Json(super::health::slskd_status(deps.probes.as_ref()))
}

/// Live SABnzbd status against the saved config (admin only).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/sabnzbd/status",
    responses((status = 200, description = "SABnzbd status", body = UsenetStatusResponse)))]
pub async fn get_sabnzbd_status(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Json<UsenetStatusResponse> {
    Json(super::health::usenet_status(deps.probes.sabnzbd()))
}

/// Live NZBGet status against the saved config (admin only).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/nzbget/status",
    responses((status = 200, description = "NZBGet status", body = UsenetStatusResponse)))]
pub async fn get_nzbget_status(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Json<UsenetStatusResponse> {
    Json(super::health::usenet_status(deps.probes.nzbget()))
}

/// Deemix's status from the last check of the saved config (admin only).
#[utoipa::path(get, tag = "imports", path = "/api/v3/acquire/deemix/status",
    responses((status = 200, description = "Deemix status", body = DeemixStatusResponse)))]
pub async fn get_deemix_status(
    State(deps): State<ImportsDeps>,
    _admin: Admin,
) -> Json<DeemixStatusResponse> {
    Json(deps.probes.deemix_status())
}
