//! Body and query extractors that answer in the shared error envelope
//! instead of axum's plain-text rejections.

use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Query, Request, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
};
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// Fixed 400 message when a JSON request body cannot be decoded.
pub const INVALID_BODY_MESSAGE: &str = "Invalid request body";
/// Fixed 400 message when query parameters cannot be decoded.
pub const INVALID_QUERY_MESSAGE: &str = "Invalid query parameters";

/// A JSON body. A malformed one is 400 `INVALID_INPUT`, an oversized one
/// 413 `PAYLOAD_TOO_LARGE`. A syntactically valid body missing a required
/// field names only that field, never the serde diagnostic.
pub struct ValidJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ValidJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(cause) if cause.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(ApiError::too_large())
            }
            Err(JsonRejection::JsonDataError(cause)) => {
                tracing::debug!(%cause, "rejected invalid JSON request body");
                match missing_field_name(&cause.to_string()) {
                    Some(field) => Err(ApiError::invalid_input(format!(
                        "The field {field} is required."
                    ))),
                    None => Err(ApiError::invalid_input(INVALID_BODY_MESSAGE)),
                }
            }
            Err(cause) => {
                tracing::debug!(%cause, "rejected invalid JSON request body");
                Err(ApiError::invalid_input(INVALID_BODY_MESSAGE))
            }
        }
    }
}

/// The field a serde `missing field` error names, when it is a plain key.
fn missing_field_name(error: &str) -> Option<&str> {
    let rest = error.split_once("missing field `")?.1;
    let (field, _) = rest.split_once('`')?;
    (!field.is_empty()
        && field.len() <= 64
        && field
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then_some(field)
}

/// A query string. A malformed one is 400 `INVALID_INPUT`. It reads only
/// the request parts, so it may sit before a body extractor.
pub struct ValidQuery<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for ValidQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|cause| {
                tracing::debug!(%cause, "rejected invalid query string");
                ApiError::invalid_input(INVALID_QUERY_MESSAGE)
            })
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, response::IntoResponse as _};

    use super::*;

    async fn reject(body: Vec<u8>) -> axum::response::Response {
        reject_as::<serde_json::Value>(body).await
    }

    async fn reject_as<T: DeserializeOwned>(body: Vec<u8>) -> axum::response::Response {
        let request = Request::put("/")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        match ValidJson::<T>::from_request(request, &()).await {
            Ok(_) => panic!("the body was accepted"),
            Err(error) => error.into_response(),
        }
    }

    #[tokio::test]
    async fn rejections_answer_in_the_envelope_and_oversize_is_413() {
        // axum's default body limit is 2 MiB.
        let oversized = format!("\"{}\"", "a".repeat(2 * 1024 * 1024));
        let response = reject(oversized.into_bytes()).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let response = reject(b"{".to_vec()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], "INVALID_INPUT");
        let message = json["error"]["message"].as_str().unwrap();
        assert_eq!(message, INVALID_BODY_MESSAGE);
        assert!(
            !message.contains("EOF") && !message.contains("line") && !message.contains("column")
        );
    }

    #[derive(serde::Deserialize)]
    struct NeedsOrigin {
        #[allow(dead_code)]
        origins: Vec<String>,
    }

    #[tokio::test]
    async fn a_missing_required_field_names_only_that_field() {
        let response = reject_as::<NeedsOrigin>(b"{}".to_vec()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], "INVALID_INPUT");
        assert_eq!(json["error"]["message"], "The field origins is required.");
        assert!(!json.to_string().contains("line"));
    }
}
