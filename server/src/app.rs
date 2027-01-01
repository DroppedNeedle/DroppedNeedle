//! Router assembly, and the order a request passes through, outermost
//! first:
//!
//! 1. HSTS, so every response can carry the header, the 404 outside the
//!    base included. It adds one only when the Security settings ask.
//! 2. The base-path split. `BASE_PATH` is stripped once, on a segment
//!    boundary, so everything below (layers, session gate, routes, web UI)
//!    sees base-relative paths. A request outside the base gets the 404
//!    envelope, with its own request scope and content-security header.
//! 3. The content-security layer (every native response; the compat shims
//!    are left alone), compression, and `request_scope` (request id, span,
//!    the 5xx boundary). They wrap steps 4 and 5, fallbacks included.
//! 4. Pre-routing. On a compat path (`/subsonic`, `/jellyfin`, `/share/`,
//!    in any case) a preflight answers 204 with compat CORS before auth, a
//!    case-variant path is rewritten to the casing its compat route
//!    recorded (Feishin posts lower-case Jellyfin paths), and every answer
//!    carries compat CORS and no 404 carries `Allow`, so a native 404 or
//!    405 there looks like a disabled protocol's 404 and the enabled
//!    protocols and their routes cannot be enumerated. Any other path goes
//!    through the debug-only CORS layer when the constructor enables it.
//! 5. The router: the routes, a plain 404 fallback that serves the web UI
//!    for a GET outside the API and compat paths, and a plain 405.
//!
//! Step 4 has to come before routing. The router's
//! `method_not_allowed_fallback` replaces every route's default method
//! fallback, layered ones included, so no layer on an inner router sees an
//! OPTIONS or wrong-method request on an existing path: it goes straight to
//! the 405. A layer also runs after its route matched, so a path it
//! rewrote would never match again. Subsonic and Jellyfin keep their own
//! wrong-method answers (Subsonic's envelope, Jellyfin's empty 404 while
//! its API is off) because each sets its own fallback, and a fallback that
//! is not the default is never replaced. Axum still adds `Allow` to such an
//! answer outside the route's layers, so step 4 takes it off a 404.
//!
//! Inside the router, matching does not follow registration order (an
//! overlap panics at build). Every route is registered through the kernel's
//! mount API (`route_gate` in the gates crate refuses any other). What is
//! load-bearing is which layers wrap which routes:
//! - Areas declare their routes as [`Routes`], in posture groups (public,
//!   user, curator, admin, own credential), and [`mount`] lists them once.
//!   Each group is layered on its own and merged at the root: the user,
//!   curator and admin groups get the rate limiter, then the session gate
//!   outside it, so the limiter keys signed-in callers by user; the public
//!   group gets the limiter alone. The API document comes from the same
//!   list.
//! - A path may carry methods from several groups (a user GET beside an
//!   admin DELETE); each method keeps its own group's layers.
//! - The wrapped trio is the wrapped-key group: outside the session gate,
//!   with the shared rate limiter alone. Its `X-Wrapped-API-Key` extractor
//!   is the only credential, and moving those routes to the public group
//!   would wrongly make them public.
//! - The compat shims register through the compat mount and merge outside
//!   the session gate too: they carry their own app-password auth plus the
//!   compat layers (CORS, limits), and never inherit `/api` session auth.

use axum::{
    Router,
    extract::Request,
    http::{Extensions, HeaderMap, StatusCode, Version, header},
    middleware,
    response::IntoResponse,
};
use tower::{Layer as _, ServiceExt as _};
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};

use crate::{
    handlers,
    middleware::{Boundary, request_scope},
    security_headers::{
        ContentSecurity, TransportSecurity, content_security, strict_transport_security,
    },
    state::AppState,
    web::WebUi,
};
use droppedneedle_auth::session::{
    event_stream, middleware::require_session, rate_limit::rate_limit,
};
use droppedneedle_catalog::{
    artwork, collections, discover, local, metadata, search, sound, version, wrapped, youtube,
};
use droppedneedle_compat::{
    http::{canonicalize_case, preflight, stamp_cors},
    shared::path_case::{is_compat_path, is_speaker_path},
};
use droppedneedle_kernel::mount::{Postures, Routes, routes};
use utoipa::openapi::OpenApi;

/// Build the application router without a web UI.
pub fn create_app(state: AppState) -> Router {
    create_app_with_web(state, None)
}

/// Build the full application router, serving `web` as the fallback when
/// given.
pub fn create_app_with_web(state: AppState, web: Option<WebUi>) -> Router {
    let boundary = Boundary::from_state(&state);
    let security = ContentSecurity::from_state(&state);
    let hsts = middleware::from_fn_with_state(
        TransportSecurity::from_state(&state),
        strict_transport_security,
    );
    let app = pre_routing(&state, routes(&state, web))
        .layer(middleware::from_fn_with_state(
            boundary.clone(),
            request_scope,
        ))
        .layer(compression_layer())
        .layer(middleware::from_fn_with_state(
            security.clone(),
            content_security,
        ));
    under_base(&state.config.base_path, app, boundary, security).layer(hsts)
}

/// `app` served under `base_path`: a request outside the base gets the 404
/// envelope, with its own request scope and content-security header.
pub(crate) fn under_base(
    base_path: &str,
    app: Router,
    boundary: Boundary,
    security: ContentSecurity,
) -> Router {
    if base_path.is_empty() {
        return app;
    }
    let base_path = base_path.to_owned();
    let outside_base = Router::new()
        .fallback(handlers::fallback_404)
        .layer(middleware::from_fn_with_state(boundary, request_scope))
        .layer(middleware::from_fn_with_state(security, content_security));
    // Strip the base by hand rather than with `Router::nest`, which does
    // not route `{base}/` (the SPA's own root URL) into the app.
    Router::new().fallback(move |request: Request| async move {
        match base_relative_uri(&base_path, request.uri()) {
            Some(uri) => {
                let (mut parts, body) = request.into_parts();
                parts.uri = uri;
                forward(app, Request::from_parts(parts, body)).await
            }
            None => forward(outside_base, request).await,
        }
    })
}

/// `uri` with the base path removed, on a segment boundary: `{base}` and
/// `{base}/` become `/`, `{base}/x` becomes `/x`. `None` when the request
/// is outside the base.
fn base_relative_uri(base_path: &str, uri: &axum::http::Uri) -> Option<axum::http::Uri> {
    let rest = uri.path().strip_prefix(base_path)?;
    let path = match rest {
        "" => "/",
        rest if rest.starts_with('/') => rest,
        _ => return None,
    };
    let target = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    target.parse().ok()
}

/// The pre-routing step in front of `routes` (step 4 in the module docs).
fn pre_routing(state: &AppState, routes: Router) -> Router {
    let native = if state.config.debug_cors {
        Router::new().fallback_service(debug_cors_layer().layer(routes.clone()))
    } else {
        routes.clone()
    };
    let templates = state.compat.templates();
    Router::new().fallback(move |mut request: Request| async move {
        if !is_compat_path(request.uri().path()) {
            return forward(native, request).await;
        }
        if let Some(preflight) = preflight(&request) {
            return preflight;
        }
        canonicalize_case(&templates, &mut request);
        let mut response = forward(routes, request).await;
        stamp_cors(&mut response);
        if response.status() == StatusCode::NOT_FOUND {
            response.headers_mut().remove(header::ALLOW);
        }
        response
    })
}

/// Forward a request to an inner router while preserving lengthless `HEAD`
/// responses. An inner `Router::oneshot` replaces every `HEAD` body with
/// `Body::empty()` (exact size hint 0) after skipping `Content-Length`; without
/// re-wrapping in an unsized empty body, the outer `Router` would stamp a bogus
/// `Content-Length: 0` onto live transcode `HEAD` and `304 Not Modified` answers.
async fn forward(router: Router, request: Request) -> axum::response::Response {
    let head = request.method() == axum::http::Method::HEAD;
    let mut response = answer(router.oneshot(request).await);
    if head && !response.headers().contains_key(header::CONTENT_LENGTH) {
        *response.body_mut() = axum::body::Body::from_stream(futures_util::stream::empty::<
            Result<axum::body::Bytes, std::convert::Infallible>,
        >());
    }
    response
}

/// The response of a service that cannot fail.
fn answer(
    result: Result<axum::response::Response, std::convert::Infallible>,
) -> axum::response::Response {
    match result {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// Every area mounted through [`Routes`], listed once. Serving and the API
/// document both read this list.
fn mount(m: Mount<'_>) -> Mount<'_> {
    m.area(health_routes(), handlers::HealthState::serving)
        .area(openapi_routes(), |_| handlers::OpenApiCache::default())
        .area(crate::admin::routes(), |state| state.admin.clone())
        .area(
            crate::admin::problems::routes(),
            crate::admin::problems::Problems::from_state,
        )
        .area(crate::setup::routes(), |state| state.setup.clone())
        .area(crate::settings::wiring::routes(), |state| {
            state.settings.clone()
        })
        .area(crate::appearance::wiring::routes(), |state| {
            state.settings.appearance().clone()
        })
        .area(crate::layouts::wiring::routes(), |state| {
            state.layouts.clone()
        })
        .area(crate::cards::wiring::routes(), |state| state.cards.clone())
        .area(crate::notifications::wiring::settings_routes(), |state| {
            (state.notifications.clone(), state.settings.clone())
        })
        .area(crate::notifications::wiring::routes(), |state| {
            state.notifications.clone()
        })
        .area(droppedneedle_plugins::wiring::routes(), |state| {
            state.plugins.clone()
        })
        .area(droppedneedle_auth::wiring::routes(), |state| {
            state.auth.clone()
        })
        .area(event_stream::routes(), |state| {
            event_stream::StreamRoute::new(
                state.events.clone(),
                event_stream::session_check(
                    state.auth.session_auth.store.clone(),
                    state.auth.session_auth.clock.clone(),
                ),
            )
        })
        .area(droppedneedle_media::routes(), |state| state.media.clone())
        .area(droppedneedle_compat::user_settings::routes(), |state| {
            state.compat.user_settings()
        })
        .area(droppedneedle_compat::my_shares::routes(), |state| {
            state.compat.share_links()
        })
        .area(droppedneedle_compat::play_queue::routes(), |state| {
            state.compat.play_queue()
        })
        .area(
            droppedneedle_media::remotes::playlist_sync::routes(),
            |state| state.jobs.playlist_sync(),
        )
        .area(droppedneedle_library::wiring::routes(), |state| {
            state.library_services.clone()
        })
        .area(local::routes(), |state| state.catalog.local.clone())
        .area(collections::smart_playlists::routes(), |state| {
            state.catalog.local.clone()
        })
        .area(discover::routes(), |state| state.catalog.discover.clone())
        .area(sound::routes(), |state| state.catalog.sound.clone())
        .area(collections::routes(), |state| {
            state.catalog.collections.clone()
        })
        .area(artwork::covers::routes(), |state| {
            state.catalog.covers.clone()
        })
        .area(version::routes(), |state| state.catalog.version.clone())
        .area(wrapped::routes(), |state| state.catalog.wrapped.clone())
        .area(youtube::routes(), |state| state.catalog.youtube.clone())
        .area(droppedneedle_catalog::year::routes(), |state| {
            state.catalog.year.clone()
        })
        .area(droppedneedle_catalog::jam::routes(), |state| {
            state.catalog.jams.clone()
        })
        .area(droppedneedle_compat::jam_guests::routes(), |state| {
            state.compat.jam_guests()
        })
        .area(droppedneedle_compat::speakers::http::routes(), |state| {
            state.compat.speakers()
        })
        .area(search::routes(), |state| state.catalog.search.clone())
        .area(metadata::routes(), |state| state.catalog.metadata.clone())
        .area(
            droppedneedle_catalog::concerts::handlers::routes(),
            |state| state.concerts.service(),
        )
        .area(droppedneedle_acquire::requests::routes(), |state| {
            state.acquire.requests.clone()
        })
        .area(droppedneedle_acquire::requests::mix_routes(), |state| {
            state.acquire.mix_routes()
        })
        .area(
            droppedneedle_acquire::requests::missing_tracks::routes(),
            |state| state.acquire.missing_tracks.clone(),
        )
        .area(
            droppedneedle_acquire::playlist_requests::http::routes(),
            |state| state.acquire.playlist_requests.clone(),
        )
        .area(
            droppedneedle_acquire::spotify_sync::http::routes(),
            |state| state.acquire.spotify_sync.clone(),
        )
        .area(droppedneedle_acquire::follows::routes(), |state| {
            state.acquire.requests.follows.clone()
        })
        .area(droppedneedle_acquire::downloads::routes(), |state| {
            state.acquire.downloads_routes()
        })
        .area(
            droppedneedle_acquire::downloads::health_replace_routes(),
            |state| state.acquire.health_replace_service(),
        )
        .area(droppedneedle_acquire::downloads::search_routes(), |state| {
            state.acquire.search_jobs.clone()
        })
        .area(
            droppedneedle_acquire::drop_import::http::routes(),
            |state| state.acquire.drops.clone(),
        )
        .area(droppedneedle_acquire::held::http::routes(), |state| {
            state.acquire.held.clone()
        })
        .area(
            droppedneedle_acquire::import_folder::http::routes(),
            |state| state.acquire.import_folder.clone(),
        )
        .area(
            droppedneedle_acquire::imports::handlers::routes(),
            |state| state.acquire.imports.clone(),
        )
}

/// The server crate's health route.
fn health_routes() -> Routes<handlers::HealthState> {
    Routes::new().public(routes!(handlers::health))
}

/// The server crate's OpenAPI document route, backed by its lazy byte cache.
fn openapi_routes() -> Routes<handlers::OpenApiCache> {
    Routes::new().public(routes!(handlers::openapi_json))
}

/// The document entries of every mounted area, built without state.
pub(crate) fn document() -> OpenApi {
    mount(Mount::document()).document
}

/// Collects the areas: their routes when serving, their document always.
struct Mount<'a> {
    state: Option<&'a AppState>,
    routes: Routes,
    document: OpenApi,
}

impl<'a> Mount<'a> {
    fn serve(state: &'a AppState) -> Self {
        Self {
            state: Some(state),
            routes: Routes::new(),
            document: OpenApi::default(),
        }
    }

    fn document() -> Self {
        Self {
            state: None,
            routes: Routes::new(),
            document: OpenApi::default(),
        }
    }

    fn area<S: Clone + Send + Sync + 'static>(
        mut self,
        routes: Routes<S>,
        state: impl FnOnce(&AppState) -> S,
    ) -> Self {
        self.document.merge(routes.openapi());
        if let Some(app) = self.state {
            self.routes = self.routes.merge(routes.with_state(state(app)));
        }
        self
    }
}

/// Each posture group with its own layers, merged at the root. User,
/// curator and admin routes get the rate limiter inside the session gate,
/// so the limiter keys signed-in callers by user; public and wrapped-key
/// routes get the limiter alone, keyed by client address. A group with no
/// routes is left out: `route_layer` refuses an empty router.
fn layered(state: &AppState, routes: Routes) -> Router {
    let Postures {
        public,
        user,
        curator,
        admin,
        wrapped_key,
        // The upgrade page's routes are served only in upgrade mode
        // (`crate::upgrade_mode`); no area of the app mounts one.
        upgrade_session: _,
    } = routes.into_postures();
    let limited = |group: Router| {
        group.route_layer(middleware::from_fn_with_state(
            state.auth.limits.clone(),
            rate_limit,
        ))
    };
    let mut app = Router::new();
    for group in [public, wrapped_key] {
        let group = Router::from(group);
        if group.has_routes() {
            app = app.merge(limited(group));
        }
    }
    for group in [user, curator, admin] {
        let group = Router::from(group);
        if group.has_routes() {
            app = app.merge(limited(group).route_layer(middleware::from_fn_with_state(
                state.auth.session_auth.clone(),
                require_session,
            )));
        }
    }
    app
}

/// Every route and the 404 and 405 fallbacks, at base-relative paths.
fn routes(state: &AppState, web: Option<WebUi>) -> Router {
    let mounted = layered(state, mount(Mount::serve(state)).routes);
    let app = mounted.merge(state.compat.router());
    // Dev-only tooling routes (covers-debug). The debug-build gate
    // compiles this mount out of release binaries entirely, so no
    // production process can serve tooling however it was configured.
    #[cfg(debug_assertions)]
    let app = if droppedneedle_catalog::artwork::covers_debug::tooling_routes_enabled(&state.config)
    {
        app.merge(droppedneedle_catalog::artwork::covers_debug::router(
            state.catalog.covers.clone(),
        ))
    } else {
        app
    };
    #[cfg(any(test, feature = "test-support"))]
    let app = if state.config.test_hooks {
        app.route(
            "/__test__/typed-error",
            axum::routing::get(handlers::test_hooks::typed_error),
        )
        .route(
            "/__test__/panic",
            axum::routing::get(handlers::test_hooks::panicking_handler),
        )
        .route(
            "/__test__/raw-500",
            axum::routing::get(handlers::test_hooks::raw_500),
        )
        .route(
            "/__test__/raw-503",
            axum::routing::get(handlers::test_hooks::raw_503),
        )
        .route(
            "/__test__/unavailable/{code}",
            axum::routing::get(handlers::test_hooks::unavailable),
        )
        .route(
            "/subsonic/rest/__test__/raw-503",
            axum::routing::get(handlers::test_hooks::raw_503),
        )
        .route(
            "/jellyfin/__test__/raw-503",
            axum::routing::get(handlers::test_hooks::raw_503),
        )
    } else {
        app
    };
    // The web UI answers a GET that no route took, outside the API, speaker
    // media routes, and the compat shims. Unknown `/sonos/*` paths answer with
    // an empty 404 so speakers never receive HTML or JSON error envelopes.
    let fallback_404 = move |request: Request| async move {
        let path = request.uri().path();
        if is_speaker_path(path) {
            return StatusCode::NOT_FOUND.into_response();
        }
        if !is_compat_path(path)
            && let Some(web) = &web
            && let Some(page) = web.respond(request.method(), path, request.headers()).await
        {
            return page;
        }
        handlers::fallback_404().await.into_response()
    };
    app.fallback(fallback_404)
        .method_not_allowed_fallback(handlers::fallback_405)
}

/// Response compression (brotli or gzip, as the client accepts) for API,
/// Subsonic and Jellyfin bodies: a 500-song sync page is several hundred KB
/// of JSON or XML and shrinks about tenfold. Media is never compressed:
/// audio and images are already compressed, ranged and sized, and
/// transcodes stream live. Any response that carries `Accept-Ranges` is
/// never compressed, whatever its type: a ranged or sized media body must
/// reach the client byte for byte. Only media answers carry it: the web UI
/// drops it from its files (see `asset` in `web.rs`). Responses that already
/// carry a `Content-Encoding` (the web UI's precompressed assets) pass through
/// untouched, as do bodies under 32 bytes and event streams: an encoder
/// buffers its output, which would hold `/api/v3/events/stream` frames back.
/// `DefaultPredicate` skips `text/event-stream` too; the explicit rule keeps
/// that true if the base predicate ever changes.
fn compression_layer() -> tower_http::compression::CompressionLayer<impl Predicate> {
    let predicate = DefaultPredicate::new()
        .and(NotForContentType::SSE)
        .and(NotForContentType::const_new("audio/"))
        .and(NotForContentType::const_new("video/"))
        .and(NotForContentType::const_new("application/ogg"))
        .and(NotForContentType::const_new("application/octet-stream"))
        .and(NotForContentType::const_new("application/zip"))
        .and(NotForContentType::const_new("application/gzip"))
        .and(
            |_: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions| {
                !headers.contains_key(header::ACCEPT_RANGES)
            },
        );
    tower_http::compression::CompressionLayer::new().compress_when(predicate)
}

/// Debug-only CORS layer over the pinned localhost list. Production never
/// mounts this: `AppConfig::debug_cors` is constructor-only and `main`
/// enables it solely in debug builds.
fn debug_cors_layer() -> tower_http::cors::CorsLayer {
    use tower_http::cors::AllowOrigin;

    use droppedneedle_auth::session::cors::DEBUG_CORS_ORIGINS;

    let origins: Vec<axum::http::HeaderValue> = DEBUG_CORS_ORIGINS
        .iter()
        .filter_map(|origin| origin.parse().ok())
        .collect();
    let methods = [
        axum::http::Method::GET,
        axum::http::Method::POST,
        axum::http::Method::PUT,
        axum::http::Method::PATCH,
        axum::http::Method::DELETE,
        axum::http::Method::HEAD,
        axum::http::Method::OPTIONS,
    ];
    tower_http::cors::CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_credentials(true)
        .allow_methods(methods)
        // Explicit, never wildcard: tower-http rejects `*` headers combined
        // with credentials, and the SPA only needs these three.
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::header::RANGE,
        ])
        .expose_headers([
            axum::http::header::CONTENT_RANGE,
            axum::http::header::ACCEPT_RANGES,
            axum::http::header::CONTENT_LENGTH,
        ])
}
