//! Stream-gateway remote reads over the unified adapter.
//!
//! [`RemotesRemoteReader`] implements the gateway's [`RemoteReader`] seam:
//! it resolves the caller's stored connection for the requested source,
//! builds that source's adapter, and streams the audio by range (or reads
//! it whole for the compat whole-object path). Folder
//! scoping does not apply (byte reads address ids, not catalogs), and
//! server-side transcode is not supported for remotes, so transcode hints
//! never reach this layer.

use std::sync::Arc;

use crate::stream::engine::{AudioSource, MediaBody, StreamFault, StreamMedia};
use crate::stream::gateway::RemoteReader;
use crate::stream::ranged;

use super::source::{AdapterError, RemoteHandle};

use super::connections::{ConnectionResolver, Reads, ResolveError};
use super::models::SourceName;
use super::transport::{status_error, transport};
use droppedneedle_providers::RequestPriority;

/// Gateway remote reads over the caller's connection (own link first,
/// then the admin's shared account, like every other remote read).
pub struct RemotesRemoteReader {
    http: reqwest::Client,
    resolver: Arc<ConnectionResolver>,
}

impl RemotesRemoteReader {
    /// A reader over the shared resolver.
    pub fn with_resolver(http: reqwest::Client, resolver: Arc<ConnectionResolver>) -> Self {
        Self { http, resolver }
    }
}

impl RemotesRemoteReader {
    /// The caller's adapter for one remote source.
    async fn handle(
        &self,
        source: AudioSource,
        user_id: &str,
    ) -> Result<RemoteHandle, StreamFault> {
        let name = match source {
            AudioSource::Local => {
                // The gateway serves local reads itself and never routes
                // them here; reaching this is a programming error.
                return Err(StreamFault::Internal {
                    cause: "local read reached the remote reader".to_owned(),
                });
            }
            AudioSource::Jellyfin => SourceName::Jellyfin,
            AudioSource::Navidrome => SourceName::Navidrome,
            AudioSource::Plex => SourceName::Plex,
            AudioSource::Plugin => return Err(StreamFault::NotFound),
        };
        let resolved = self
            .resolver
            .resolve(user_id, name, RequestPriority::UserInitiated)
            .await
            .map_err(|error| match error {
                // Without a usable connection the item is unresolvable,
                // which reads as unknown rather than forbidden.
                ResolveError::NotConfigured => StreamFault::NotFound,
                ResolveError::Stale => StreamFault::Upstream {
                    source,
                    cause: error.to_string(),
                },
                ResolveError::Store(cause) => StreamFault::Internal { cause },
            })?;
        // Audio streams are not counted against the source's read bound.
        Ok(self
            .resolver
            .client(&self.http, resolved, Reads::Background))
    }

    /// Resolve and open the remote audio stream.
    ///
    /// - `head_only`: probes with `HEAD` first (reading `Content-Length` from
    ///   headers directly) and falls back to `GET Range: bytes=0-0` only when
    ///   upstream refuses `HEAD` (`405`/`501`) or omits `Content-Length`.
    /// - non-`head_only` with `range_hint`: forwards `Range` on the first `GET`
    ///   so mid-file seeks and `416` answers complete in a single round trip.
    async fn open_remote(
        &self,
        source: AudioSource,
        key: &str,
        user_id: &str,
        range_hint: Option<&str>,
        head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        let request = self
            .handle(source, user_id)
            .await?
            .audio_request(key)
            .map_err(|error| map_fault(source, error))?;
        let again = request.try_clone();

        if head_only {
            if let Some(mut head) = request.try_clone() {
                *head.method_mut() = reqwest::Method::HEAD;
                let response = execute(&self.http, head)
                    .await
                    .map_err(|error| map_fault(source, error))?;
                let status = response.status();
                if status.is_success() {
                    if let Some(total) =
                        ranged::header_content_length(&response).filter(|&len| len > 0)
                    {
                        return Ok(head_sized_media(content_type(&response), total));
                    }
                    // 2xx HEAD without Content-Length: probe with GET Range: bytes=0-0.
                } else if !matches!(status.as_u16(), 405 | 501) {
                    check_status(status).map_err(|error| map_fault(source, error))?;
                }
            }
            let mut probe = request;
            probe.headers_mut().insert(
                reqwest::header::RANGE,
                reqwest::header::HeaderValue::from_static("bytes=0-0"),
            );
            let response = execute(&self.http, probe)
                .await
                .map_err(|error| map_fault(source, error))?;
            let status = response.status();
            let ctype = content_type(&response);
            let total = match status {
                reqwest::StatusCode::PARTIAL_CONTENT => response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(ranged::parse_content_range)
                    .and_then(|cr| match cr {
                        ranged::ContentRange::Satisfied { total, .. } if total > 0 => Some(total),
                        _ => None,
                    }),
                reqwest::StatusCode::RANGE_NOT_SATISFIABLE => response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(ranged::parse_content_range)
                    .map(|cr| match cr {
                        ranged::ContentRange::Satisfied { total, .. }
                        | ranged::ContentRange::Unsatisfied { total } => total,
                    }),
                status if status.is_success() => {
                    ranged::header_content_length(&response).filter(|&len| len > 0)
                }
                other => {
                    check_status(other).map_err(|error| map_fault(source, error))?;
                    None
                }
            };
            return Ok(match total {
                Some(total) => head_sized_media(ctype, total),
                None => StreamMedia {
                    content_type: ctype,
                    total_len: 0,
                    transcoded: true,
                    estimated_len: None,
                    etag: None,
                    body: MediaBody::Empty,
                    lease: None,
                },
            });
        }

        if let Some(hint) = range_hint
            && let Ok(range_val) = reqwest::header::HeaderValue::from_str(hint)
            && let Some(mut ranged_req) = request.try_clone()
        {
            ranged_req
                .headers_mut()
                .insert(reqwest::header::RANGE, range_val);
            let response = execute(&self.http, ranged_req)
                .await
                .map_err(|error| map_fault(source, error))?;
            let status = response.status();
            let ctype = content_type(&response);
            match status {
                reqwest::StatusCode::PARTIAL_CONTENT => {
                    let parsed = response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(ranged::parse_content_range);
                    if let (
                        Some(ranged::ContentRange::Satisfied { start, end, total }),
                        Some(again),
                    ) = (parsed, again.as_ref().and_then(reqwest::Request::try_clone))
                        && total > 0
                    {
                        return Ok(sized_media(
                            ctype,
                            total,
                            response,
                            ranged::InitialSpan::partial(start, end),
                            self.http.clone(),
                            again,
                        ));
                    }
                    // Malformed 206 without valid Content-Range: fall through to unranged GET.
                }
                reqwest::StatusCode::OK => {
                    let sized = ranged::header_content_length(&response).filter(|&len| len > 0);
                    return Ok(match (sized, again) {
                        (Some(total), Some(again)) => sized_media(
                            ctype,
                            total,
                            response,
                            ranged::InitialSpan::full(total, true),
                            self.http.clone(),
                            again,
                        ),
                        _ => unsized_media(ctype, response),
                    });
                }
                reqwest::StatusCode::RANGE_NOT_SATISFIABLE => {
                    let parsed = response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(ranged::parse_content_range);
                    if let Some(ranged::ContentRange::Unsatisfied { total }) = parsed {
                        let body = match again {
                            Some(again) if total > 0 => MediaBody::Spans(ranged::spans(
                                response,
                                ranged::InitialSpan::empty(),
                                ranged::response_chunks,
                                range_reopen(self.http.clone(), again),
                            )),
                            _ => MediaBody::Empty,
                        };
                        return Ok(StreamMedia {
                            content_type: ctype,
                            total_len: total,
                            transcoded: false,
                            estimated_len: None,
                            etag: None,
                            body,
                            lease: None,
                        });
                    }
                    // 416 without usable Content-Range: fall through to unranged GET.
                }
                other => {
                    check_status(other).map_err(|error| map_fault(source, error))?;
                    return Ok(unsized_media(ctype, response));
                }
            }
        }

        let response = send(&self.http, request)
            .await
            .map_err(|error| map_fault(source, error))?;
        let ctype = content_type(&response);
        let sized = ranged::header_content_length(&response).filter(|&len| len > 0);
        Ok(match (sized, again) {
            (Some(total), Some(again)) => sized_media(
                ctype,
                total,
                response,
                ranged::InitialSpan::full(total, false),
                self.http.clone(),
                again,
            ),
            _ => unsized_media(ctype, response),
        })
    }
}

fn head_sized_media(content_type: String, total: u64) -> StreamMedia {
    StreamMedia {
        content_type,
        total_len: total,
        transcoded: false,
        estimated_len: None,
        etag: None,
        body: MediaBody::Empty,
        lease: None,
    }
}

fn sized_media(
    content_type: String,
    total: u64,
    response: reqwest::Response,
    initial: ranged::InitialSpan,
    http: reqwest::Client,
    again: reqwest::Request,
) -> StreamMedia {
    StreamMedia {
        content_type,
        total_len: total,
        transcoded: false,
        estimated_len: None,
        etag: None,
        body: MediaBody::Spans(ranged::spans(
            response,
            initial,
            ranged::response_chunks,
            range_reopen(http, again),
        )),
        lease: None,
    }
}

fn unsized_media(content_type: String, response: reqwest::Response) -> StreamMedia {
    StreamMedia {
        content_type,
        total_len: 0,
        transcoded: true,
        estimated_len: None,
        etag: None,
        body: MediaBody::Chunks(ranged::response_chunks(response)),
        lease: None,
    }
}

impl RemoteReader for RemotesRemoteReader {
    async fn open_stream(
        &self,
        source: AudioSource,
        key: &str,
        user_id: &str,
        range_hint: Option<&str>,
        head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        self.open_remote(source, key, user_id, range_hint, head_only)
            .await
    }
}

/// How long a remote server may take to start answering an audio request.
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Execute one audio request within [`SEND_TIMEOUT`] without mapping HTTP
/// status codes yet, so callers can inspect `206`/`416`/`405`/`501` before
/// falling back to [`check_status`].
async fn execute(
    http: &reqwest::Client,
    request: reqwest::Request,
) -> Result<reqwest::Response, AdapterError> {
    tokio::time::timeout(SEND_TIMEOUT, http.execute(request))
        .await
        .map_err(|_| AdapterError::Transport("the server did not answer in time".to_owned()))?
        .map_err(transport)
}

fn check_status(status: reqwest::StatusCode) -> Result<(), AdapterError> {
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(AdapterError::NotFound);
    }
    match status_error(status, "audio request") {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Send one audio request and require a success status. `http` is the
/// remote-audio client (connect timeout only, no redirects), so only the
/// start of the answer is timed here, by [`SEND_TIMEOUT`]; the body is
/// paced by [`ranged::IDLE_TIMEOUT`] per chunk, so a long track is never
/// cut off mid-play. A redirect is refused as an error status, so a
/// server token never goes to another host.
async fn send(
    http: &reqwest::Client,
    request: reqwest::Request,
) -> Result<reqwest::Response, AdapterError> {
    let response = execute(http, request).await?;
    check_status(response.status())?;
    Ok(response)
}

/// Re-send the audio request with a `Range` header.
fn range_reopen(http: reqwest::Client, request: reqwest::Request) -> ranged::RangeOpen {
    Box::new(move |range| {
        Box::pin(async move {
            let mut request = request;
            let value = reqwest::header::HeaderValue::from_str(&range)
                .map_err(|error| error.to_string())?;
            request.headers_mut().insert(reqwest::header::RANGE, value);
            send(&http, request)
                .await
                .map_err(|error| error.to_string())
        })
    })
}

/// The upstream content type, or `audio/mpeg` when it names none.
fn content_type(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("audio/mpeg")
        .to_owned()
}

/// Map an adapter failure onto the gateway fault spelling. Upstream detail
/// rides as the fault's cause to the log; only the invalid-key message is
/// user-facing.
fn map_fault(source: AudioSource, error: AdapterError) -> StreamFault {
    match error {
        AdapterError::NotConfigured | AdapterError::NotFound => StreamFault::NotFound,
        AdapterError::Auth | AdapterError::Api(_) | AdapterError::Transport(_) => {
            StreamFault::Upstream {
                source,
                cause: error.to_string(),
            }
        }
        AdapterError::Unsupported(message) => StreamFault::InvalidInput { message },
    }
}
