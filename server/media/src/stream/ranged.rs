//! Range proxying for upstream HTTP audio (remote servers and plugin
//! URLs). When the caller's single-range request is forwarded on the initial
//! open, a matching `206` (or `200` if upstream ignored `Range`) serves the
//! span without a second round trip; any other span asks the upstream for
//! just that range, so a seek never pulls the bytes before it. Bodies move
//! one upstream chunk at a time, so memory stays bounded whatever the file
//! size.

use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::{StreamExt as _, TryStreamExt as _};

use super::engine::{ChunkStream, SpanOpener};

/// How long an upstream may go quiet mid-body before the stream fails.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Turns an upstream response into body chunks.
pub type ChunkFn = fn(reqwest::Response) -> ChunkStream;

/// Opens the upstream again with a `Range` header value.
pub type RangeOpen =
    Box<dyn FnOnce(String) -> BoxFuture<'static, Result<reqwest::Response, String>> + Send>;

/// Parse the `Content-Length` header directly, needed on `HEAD` responses
/// where hyper reports an empty body (`size_hint().exact() == Some(0)`).
pub fn header_content_length(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// Sanitize a client `Range` header for forwarding to an upstream direct open.
/// Returns `None` when `if_range` is present (ETag cannot be checked before
/// opening), or when `range` is absent, malformed, multi-range, or empty.
pub fn sanitize_range_hint(range: Option<&str>, if_range: Option<&str>) -> Option<String> {
    if if_range.is_some() {
        return None;
    }
    let trimmed = range?.trim();
    let spec = trimmed.strip_prefix("bytes=")?;
    let (start_str, end_str) = spec.split_once('-')?;
    if start_str.is_empty() && end_str.is_empty() {
        return None;
    }
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(start_str) || !digits(end_str) {
        return None;
    }
    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
    } else {
        let start: u64 = start_str.parse().ok()?;
        if !end_str.is_empty() {
            let end: u64 = end_str.parse().ok()?;
            if start > end {
                return None;
            }
        }
    }
    Some(trimmed.to_owned())
}

/// Parsed RFC 9110 `Content-Range` bytes value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentRange {
    /// `bytes <start>-<end>/<total>` with `start <= end < total`.
    Satisfied { start: u64, end: u64, total: u64 },
    /// `bytes */<total>` (typically on HTTP 416).
    Unsatisfied { total: u64 },
}

/// Parse a `Content-Range` header in bytes (`bytes start-end/total` or
/// `bytes */total`). Unknown totals (`/*`) and invalid bounds return `None`.
pub fn parse_content_range(value: &str) -> Option<ContentRange> {
    let trimmed = value.trim();
    let rest = trimmed
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bytes"))
        .and_then(|_| trimmed.get(5..))?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let (span, total_str) = rest.trim_start().split_once('/')?;
    let total: u64 = total_str.trim().parse().ok()?;
    let span = span.trim();
    if span == "*" {
        return Some(ContentRange::Unsatisfied { total });
    }
    let (start_str, end_str) = span.split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if start > end || end >= total {
        return None;
    }
    Some(ContentRange::Satisfied { start, end, total })
}

/// Byte span already buffered in the initial upstream response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitialSpan {
    /// First byte offset carried by the initial response.
    pub start: u64,
    /// Last byte offset (inclusive) carried by the initial response.
    pub end_inclusive: u64,
    /// True when the initial response carries no usable body bytes (e.g. 416).
    pub empty: bool,
    /// True when the initial response was a `206 Partial Content`, so wider or
    /// block-aligned spans containing the requested slice can be trimmed in place.
    pub is_partial: bool,
    /// True when a `Range` hint was sent and upstream answered `200 OK` from
    /// byte 0 anyway, so any requested span can be skipped forward in-stream
    /// without opening a second connection.
    pub upstream_ignored_range: bool,
}

impl InitialSpan {
    /// Whole object from byte 0 (`total > 0`).
    pub fn full(total: u64, upstream_ignored_range: bool) -> Self {
        if total == 0 {
            Self::empty()
        } else {
            Self {
                start: 0,
                end_inclusive: total - 1,
                empty: false,
                is_partial: false,
                upstream_ignored_range,
            }
        }
    }

    /// Partial range `start..=end_inclusive` from a `206` answer.
    pub fn partial(start: u64, end_inclusive: u64) -> Self {
        Self {
            start,
            end_inclusive,
            empty: false,
            is_partial: true,
            upstream_ignored_range: false,
        }
    }

    /// No usable bytes in the initial response (e.g. upstream `416`): any
    /// satisfiable span will reopen cleanly from upstream.
    pub fn empty() -> Self {
        Self {
            start: 0,
            end_inclusive: 0,
            empty: true,
            is_partial: false,
            upstream_ignored_range: false,
        }
    }
}

/// `take` bytes of `chunks` after skipping the first `skip`. Ending short
/// fails the stream, so a response never sends less than it advertised.
pub fn byte_window(chunks: ChunkStream, skip: u64, take: u64) -> ChunkStream {
    futures_util::stream::unfold(Some((chunks, skip, take)), |state| async move {
        let (mut chunks, mut skip, remaining) = state?;
        if remaining == 0 {
            return None;
        }
        loop {
            match chunks.next().await {
                Some(Ok(mut chunk)) => {
                    let len = chunk.len() as u64;
                    if skip >= len {
                        skip -= len;
                        continue;
                    }
                    chunk.drain(..usize::try_from(skip).unwrap_or(chunk.len()));
                    let keep = remaining.min(chunk.len() as u64);
                    chunk.truncate(usize::try_from(keep).unwrap_or(chunk.len()));
                    return Some((Ok(chunk), Some((chunks, 0, remaining - keep))));
                }
                Some(Err(error)) => return Some((Err(error), None)),
                None => {
                    return Some((
                        Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "upstream audio ended before the advertised length",
                        )),
                        None,
                    ));
                }
            }
        }
    })
    .fuse()
    .boxed()
}

/// Span opener over a sized upstream object. `first` is the open that
/// learned the size (carrying [`InitialSpan`]); `reopen` asks for a range if
/// `first` does not already hold the requested span.
pub fn spans(
    first: reqwest::Response,
    initial: InitialSpan,
    chunks: ChunkFn,
    reopen: RangeOpen,
) -> SpanOpener {
    Box::new(move |start, len| {
        if len == 0 {
            drop(first);
            return futures_util::stream::empty().boxed();
        }
        let Some(end_inclusive) = start.checked_add(len - 1) else {
            drop(first);
            return futures_util::stream::once(async {
                Err(std::io::Error::other("requested byte range overflows"))
            })
            .boxed();
        };
        if !initial.empty
            && (initial.is_partial || initial.upstream_ignored_range || start == initial.start)
            && initial.start <= start
            && end_inclusive <= initial.end_inclusive
        {
            return byte_window(chunks(first), start - initial.start, len);
        }
        drop(first);
        let range = format!("bytes={start}-{end_inclusive}");
        futures_util::stream::once(async move {
            let response = reopen(range).await.map_err(std::io::Error::other)?;
            match response.status().as_u16() {
                206 => {
                    let served = response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|value| value.to_str().ok())
                        .and_then(parse_content_range);
                    match served {
                        Some(ContentRange::Satisfied {
                            start: served_start,
                            end: served_end,
                            ..
                        }) if served_start <= start && served_end >= end_inclusive => {
                            Ok(byte_window(chunks(response), start - served_start, len))
                        }
                        _ => Err(std::io::Error::other(
                            "upstream answered a different range than asked",
                        )),
                    }
                }
                200 => Ok(byte_window(chunks(response), start, len)),
                status => Err(std::io::Error::other(format!(
                    "upstream range request answered {status}"
                ))),
            }
        })
        .try_flatten()
        .boxed()
    })
}

/// A response body as chunks, each due within [`IDLE_TIMEOUT`].
pub fn response_chunks(response: reqwest::Response) -> ChunkStream {
    futures_util::stream::unfold(Some(response), |state| async move {
        let mut response = state?;
        match tokio::time::timeout(IDLE_TIMEOUT, response.chunk()).await {
            Ok(Ok(Some(bytes))) => Some((Ok(bytes.to_vec()), Some(response))),
            Ok(Ok(None)) => None,
            // The URL can carry credentials (Subsonic auth is in the query).
            Ok(Err(error)) => Some((Err(std::io::Error::other(error.without_url())), None)),
            Err(_) => Some((Err(std::io::Error::other("upstream audio stalled")), None)),
        }
    })
    .fuse()
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: &[&[u8]]) -> ChunkStream {
        let parts: Vec<_> = parts.iter().map(|part| Ok(part.to_vec())).collect();
        futures_util::stream::iter(parts).boxed()
    }

    #[tokio::test]
    async fn window_skips_and_cuts_across_chunks() {
        let out: Vec<u8> = byte_window(chunks(&[b"abc", b"defg", b"hij"]), 2, 6)
            .try_concat()
            .await
            .unwrap();
        assert_eq!(out, b"cdefgh");
        let short = byte_window(chunks(&[b"abc"]), 1, 5).try_concat().await;
        assert!(short.is_err());
    }

    #[test]
    fn content_range_parses_satisfied_and_unsatisfied() {
        assert_eq!(
            parse_content_range("bytes 100-199/1000"),
            Some(ContentRange::Satisfied {
                start: 100,
                end: 199,
                total: 1000
            })
        );
        assert_eq!(
            parse_content_range("BYTES */1000"),
            Some(ContentRange::Unsatisfied { total: 1000 })
        );
        assert_eq!(parse_content_range("bytes 0-9/*"), None);
        assert_eq!(parse_content_range("bytes 20-10/100"), None);
        assert_eq!(parse_content_range("bytes 0-100/100"), None);
        assert_eq!(parse_content_range("items 0-9/100"), None);
    }

    #[test]
    fn sanitize_range_hint_guards_if_range_and_malformed_values() {
        assert_eq!(
            sanitize_range_hint(Some(" bytes=20-39 "), None).as_deref(),
            Some("bytes=20-39")
        );
        assert_eq!(
            sanitize_range_hint(Some("bytes=100-"), None).as_deref(),
            Some("bytes=100-")
        );
        assert_eq!(
            sanitize_range_hint(Some("bytes=-50"), None).as_deref(),
            Some("bytes=-50")
        );
        assert_eq!(
            sanitize_range_hint(Some("bytes=20-39"), Some("\"etag\"")),
            None
        );
        assert_eq!(sanitize_range_hint(Some("bytes=0-1, 2-3"), None), None);
        assert_eq!(sanitize_range_hint(Some("bytes=30-20"), None), None);
        assert_eq!(sanitize_range_hint(Some("bytes=-0"), None), None);
        assert_eq!(sanitize_range_hint(Some("bytes=-"), None), None);
        assert_eq!(sanitize_range_hint(Some("items=0-9"), None), None);
    }

    #[tokio::test]
    async fn spans_supports_wider_block_aligned_206_initial_and_reopen() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let payload: Vec<u8> = (0..100u8).collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload_bg = payload.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let bytes = payload_bg.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let slice = &bytes[0..=63];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-63/100\r\nContent-Length: {}\r\n\r\n",
                        slice.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                });
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/block");

        // 1. Block-aligned initial 206 (bytes 0-63/100) serves bytes 20-39 with 0 reopens.
        let first = client.get(&url).send().await.unwrap();
        let reopens = Arc::new(AtomicUsize::new(0));
        let reopens_c = Arc::clone(&reopens);
        let open = spans(
            first,
            InitialSpan::partial(0, 63),
            response_chunks,
            Box::new(move |_| {
                reopens_c.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Err("unexpected reopen".to_owned()) })
            }),
        );
        let out: Vec<u8> = open(20, 20).try_concat().await.unwrap();
        assert_eq!(out, payload[20..40]);
        assert_eq!(reopens.load(Ordering::SeqCst), 0);

        // 2. Reopen returning wider block-aligned 206 (bytes 0-63/100) slices bytes 20-39 cleanly.
        let dummy = client.get(&url).send().await.unwrap();
        let client_reopen = client.clone();
        let url_reopen = url.clone();
        let open = spans(
            dummy,
            InitialSpan::empty(),
            response_chunks,
            Box::new(move |range| {
                Box::pin(async move {
                    assert_eq!(range, "bytes=20-39");
                    client_reopen
                        .get(&url_reopen)
                        .send()
                        .await
                        .map_err(|e| e.to_string())
                })
            }),
        );
        let out: Vec<u8> = open(20, 20).try_concat().await.unwrap();
        assert_eq!(out, payload[20..40]);

        server.abort();
    }
}
