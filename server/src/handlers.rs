//! Thin Axum handlers. Each handler answers one route and returns typed
//! errors; status mapping lives in `error::ApiError`.

use std::sync::{Arc, Mutex};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderName, HeaderValue, header},
};
use serde::Serialize;
use utoipa::{OpenApi as _, ToSchema};

use crate::{docs::ApiDoc, state::AppState};
use droppedneedle_kernel::{
    db::Db,
    error::{ApiError, Unavailable},
};

/// What the server is doing, as the health check reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    /// Serving the app.
    Ok,
    /// Started on v2 data: serving only the upgrade page until the upgrade
    /// is done.
    Upgrade,
}

/// Health payload. The route is public, so it says nothing about the
/// server's internals; admins read those from the admin routes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HealthResponse {
    /// What the server is doing.
    pub status: HealthStatus,
    /// Human-readable running message.
    pub message: String,
}

/// What the health check reads: the database while the app is served,
/// nothing while the server waits for its upgrade.
#[derive(Debug, Clone)]
pub enum HealthState {
    /// Serving the app over this database.
    Serving(Db),
    /// Serving only the upgrade page.
    Upgrade,
}

impl HealthState {
    /// The health check of the app `state` serves: it reads that database.
    pub fn serving(state: &AppState) -> Self {
        Self::Serving(state.admin.db.db.clone())
    }
}

/// Liveness probe. Public, unauthenticated, cheap: one read, never a write.
/// It fails only on a fault a restart can clear (the database stopped
/// answering, or one write has held the writer for minutes), with the busy
/// answer and the cause in the log. An outside service being down never
/// fails it.
#[utoipa::path(
    get,
    tag = "health",
    path = "/health",
    responses(
        (status = 200, description = "Server is running", body = HealthResponse),
        (status = 503, description = "The database stopped answering (SERVER_BUSY)")
    )
)]
pub async fn health(State(state): State<HealthState>) -> Result<Json<HealthResponse>, ApiError> {
    let (status, message) = match state {
        HealthState::Serving(db) => {
            db.health()
                .await
                .map_err(|fault| ApiError::unavailable(Unavailable::ServerBusy, fault))?;
            (HealthStatus::Ok, "DroppedNeedle backend running")
        }
        HealthState::Upgrade => (
            HealthStatus::Upgrade,
            "DroppedNeedle is waiting for its upgrade from v2",
        ),
    };
    Ok(Json(HealthResponse {
        status,
        message: message.to_owned(),
    }))
}

/// Lazily cached serialized OpenAPI JSON payload so `/openapi.json` is built
/// and encoded once on first request instead of on every hit (and at zero boot
/// cost when never requested).
#[derive(Debug, Clone, Default)]
pub struct OpenApiCache(Arc<Mutex<Option<Bytes>>>);

/// The generated OpenAPI document feeding the TypeScript pipeline.
#[utoipa::path(
    get,
    tag = "health",
    path = "/openapi.json",
    responses((status = 200, description = "This API document", body = Object))
)]
pub async fn openapi_json(
    State(cache): State<OpenApiCache>,
) -> Result<([(HeaderName, HeaderValue); 1], Bytes), ApiError> {
    const JSON_CONTENT_TYPE: [(HeaderName, HeaderValue); 1] = [(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    )];
    if let Ok(guard) = cache.0.lock()
        && let Some(bytes) = guard.as_ref()
    {
        return Ok((JSON_CONTENT_TYPE, bytes.clone()));
    }
    let bytes = Bytes::from(serde_json::to_vec(&ApiDoc::openapi()).map_err(|error| {
        ApiError::internal(format_args!(
            "failed to serialize openapi document: {error}"
        ))
    })?);
    if let Ok(mut guard) = cache.0.lock() {
        *guard = Some(bytes.clone());
    }
    Ok((JSON_CONTENT_TYPE, bytes))
}

/// Unknown routes render the shared 404 envelope, never an empty body.
pub async fn fallback_404() -> ApiError {
    ApiError::not_found()
}

/// Known route, wrong method: the shared 405 envelope, never an empty body.
pub async fn fallback_405() -> ApiError {
    ApiError::method_not_allowed()
}

/// Failure hooks for the 5xx-leak tests. Mounted only when the state opts
/// in; the production binary never does.
#[cfg(any(test, feature = "test-support"))]
pub mod test_hooks {
    use axum::{
        Json,
        extract::{Path, RawQuery},
        http::{HeaderValue, StatusCode, header},
        response::IntoResponse,
    };

    use super::HealthResponse;
    use droppedneedle_kernel::error::{ApiError, Unavailable};

    /// Marker substrings that must never reach a response body. They look
    /// real on purpose: a filesystem path, an internal host, a secret token.
    pub const LEAK_MARKERS: &[&str] = &[
        "/srv/secrets/droppedneedle.key",
        "postgres.internal.example.com",
        "dn-secret-marker-9f31",
    ];

    fn leaky_cause() -> String {
        format!(
            "boom reading {} via {} ({})",
            LEAK_MARKERS[0], LEAK_MARKERS[1], LEAK_MARKERS[2]
        )
    }

    /// Typed server fault carrying all leak markers in its cause: a 500, or
    /// with `?status=503` a 503 with `Retry-After: 30`.
    pub async fn typed_error(RawQuery(query): RawQuery) -> ApiError {
        if query.as_deref() == Some("status=503") {
            return ApiError::fault(StatusCode::SERVICE_UNAVAILABLE, leaky_cause())
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("30"));
        }
        ApiError::internal(leaky_cause())
    }

    /// One closed-list answer, picked by its code, with the leak markers in
    /// its cause. The GitHub rate limit says 42 seconds, the provider
    /// outage 30.
    pub async fn unavailable(Path(code): Path<String>) -> ApiError {
        let variant = match code.as_str() {
            "SERVER_BUSY" => Unavailable::ServerBusy,
            "REMOTE_UNAVAILABLE" => Unavailable::MediaServer,
            "UPSTREAM_REFUSED" => Unavailable::UpstreamRefused,
            "UPSTREAM_RATE_LIMITED" => Unavailable::UpstreamRateLimited {
                retry_after: Some(42),
            },
            "UPSTREAM_ERROR" => Unavailable::UpstreamError,
            "UPSTREAM_UNREADABLE" => Unavailable::UpstreamUnreadable,
            "PROVIDER_UNAVAILABLE" => Unavailable::Provider {
                provider: "listenbrainz",
                retry_after: Some(30),
            },
            "UPGRADE_REQUIRED" => Unavailable::UpgradeRequired,
            "DISK_FULL" => Unavailable::DiskFull,
            "CARD_FEED_UNAVAILABLE" => Unavailable::CardFeed,
            _ => return ApiError::not_found(),
        };
        ApiError::unavailable(variant, leaky_cause())
    }

    /// A panicking handler. The middleware must still answer the envelope.
    /// The panic is the point: this route exists only to prove the 5xx
    /// boundary holds when handler code blows up.
    #[allow(clippy::panic)]
    pub async fn panicking_handler() -> Json<HealthResponse> {
        panic!("boom with {}", LEAK_MARKERS[2]);
    }

    /// A raw 500 bypassing `ApiError`. The middleware rewrites it.
    pub async fn raw_500() -> impl IntoResponse {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("raw failure at {} ({})", LEAK_MARKERS[0], LEAK_MARKERS[2]),
        )
    }

    /// A raw 503 with `Retry-After` bypassing `ApiError`. The middleware
    /// keeps the status and header but still rewrites the body. Also
    /// mounted under each compat prefix.
    pub async fn raw_503() -> impl IntoResponse {
        let mut response = (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("raw failure at {} ({})", LEAK_MARKERS[0], LEAK_MARKERS[2]),
        )
            .into_response();
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("120"),
        );
        response
    }
}
