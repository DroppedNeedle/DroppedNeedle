//! Shared HTTP helpers for user-run services in `acquire` (Lidarr, Prowlarr,
//! SABnzbd, NZBGet, slskd, Deemix): parsed-URL path joining, idempotent retry
//! backoff, capped error snippets with secret scrubbing, status classification,
//! and JSON decoding.

use std::time::Duration;

use droppedneedle_kernel::http_client::{BodyError, read_capped, transport_error};
use reqwest::{Response, Url};
use serde::de::DeserializeOwned;

use crate::client_error::{ClientError, Service, retry_after};

/// Default cap for non-2xx error response bodies used in log/error snippets.
pub(crate) const ERROR_BODY_BYTES: usize = 8 * 1024;

/// Parse `base` as a URL and append `segments` as path segments.
pub(crate) fn join_url(base: &str, segments: &[&str]) -> Option<Url> {
    let url = Url::parse(base.trim_end_matches('/')).ok()?;
    join_base(&url, segments)
}

/// Append `segments` as path segments onto an already-parsed base URL.
pub(crate) fn join_base(base: &Url, segments: &[&str]) -> Option<Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(segments);
    Some(url)
}

/// Send an idempotent request again on a transport error or a 5xx, with
/// exponential backoff. 4xx and logical errors return for the caller.
/// `retry` says whether one error may be tried again: a deterministic
/// refusal, such as a name the public lookup will not resolve, does not.
/// Never used for an add: sending one again could add the job twice.
pub(crate) async fn retrying<F, Fut, P>(
    send: F,
    max_attempts: u32,
    backoff: Duration,
    retry: P,
) -> Result<Response, reqwest::Error>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<Response, reqwest::Error>>,
    P: Fn(&reqwest::Error) -> bool,
{
    let max_attempts = max_attempts.max(1);
    let mut attempt = 0;
    loop {
        match send().await {
            Ok(response) if response.status().as_u16() < 500 => return Ok(response),
            Ok(response) if attempt + 1 >= max_attempts => return Ok(response),
            Ok(_) => {}
            Err(err) if attempt + 1 >= max_attempts || !retry(&err) => return Err(err),
            Err(_) => {}
        }
        attempt += 1;
        let wait = backoff.saturating_mul(2u32.saturating_pow(attempt - 1));
        tokio::time::sleep(wait).await;
    }
}

/// Read up to `max_bytes` from an error response and scrub `redact_secret`
/// if present.
pub(crate) async fn read_error_snippet(
    response: Response,
    max_bytes: usize,
    redact_secret: Option<&str>,
) -> String {
    let body = read_capped(response, max_bytes).await.unwrap_or_default();
    let mut text = String::from_utf8_lossy(&body).into_owned();
    if let Some(secret) = redact_secret
        && !secret.is_empty()
    {
        text = text.replace(secret, "<redacted>");
    }
    text
}

/// Check an answered HTTP response (`>= 300` maps to [`ClientError::for_status`])
/// and read its body under `max_bytes`.
pub(crate) async fn check_and_read(
    response: Response,
    service: Service,
    max_bytes: usize,
    too_large: impl FnOnce() -> String,
    redact_secret: Option<&str>,
    read_error_body: bool,
) -> Result<Vec<u8>, ClientError> {
    let status = response.status().as_u16();
    if status >= 300 {
        let wait = retry_after(response.headers());
        let body = if read_error_body {
            read_error_snippet(response, ERROR_BODY_BYTES, redact_secret).await
        } else {
            String::new()
        };
        return Err(ClientError::for_status(
            service,
            status,
            wait,
            body.as_bytes(),
        ));
    }
    read_capped(response, max_bytes)
        .await
        .map_err(|cause| match cause {
            BodyError::TooLarge => ClientError::decode(service, too_large()),
            BodyError::Transport(detail) => ClientError::transport(service, detail),
        })
}

/// Send one built request, mapping transport, status and size-limit errors
/// into [`ClientError`].
pub(crate) async fn send_checked(
    request: reqwest::RequestBuilder,
    service: Service,
    max_bytes: usize,
    too_large: impl FnOnce() -> String,
    redact_secret: Option<&str>,
    read_error_body: bool,
) -> Result<Vec<u8>, ClientError> {
    let response = request
        .send()
        .await
        .map_err(|cause| ClientError::transport(service, transport_error(cause)))?;
    check_and_read(
        response,
        service,
        max_bytes,
        too_large,
        redact_secret,
        read_error_body,
    )
    .await
}

/// Decode a JSON payload into `T`, classifying errors as [`ClientError::Decode`].
pub(crate) fn decode_json<T: DeserializeOwned>(
    service: Service,
    bytes: &[u8],
) -> Result<T, ClientError> {
    serde_json::from_slice(bytes).map_err(|cause| ClientError::decode(service, cause.to_string()))
}
