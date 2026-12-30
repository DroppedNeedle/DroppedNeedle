//! Byte-exact framing for every stream route: range parsing, 200/206/HEAD
//! status and headers, and the body they send.
//!
//! [`frame`] turns one opened object, the `Range` header and HEAD into
//! status, headers and body. The native, Subsonic and Jellyfin stream routes
//! and the track download all frame through it or through [`DirectSpan`], so
//! ranges, lengths and HEAD answer the same everywhere; each protocol keeps
//! only its own error body.
//!
//! # Ranges
//!
//! One `bytes=start-end` range only (suffix and open forms included), end
//! clamped to size-1, suffix longer than the file clamped to the whole
//! file. Anything else, a multi-range request included, is 416 with
//! `Content-Range: bytes */N`.

use std::borrow::Cow;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use futures_util::StreamExt as _;

use super::engine::{ChunkStream, MediaBody, StreamMedia};
use super::error::StreamError;
use super::local_files::LocatedFile;

/// Inclusive resolved byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteRange {
    /// First byte offset.
    start: u64,
    /// Last byte offset, inclusive.
    end: u64,
}

/// Parse a single `Range` header against `total_len`:
/// `bytes=start-end` (end clamped), `bytes=start-` (open), `bytes=-suffix`
/// (clamped to the whole file when longer). `None` means 416: no match,
/// both bounds empty, suffix of 0, start past the end, or an empty object.
/// Multi-range and unit forms other than `bytes=` never match.
fn parse_range(header: &str, total_len: u64) -> Option<ByteRange> {
    if total_len == 0 {
        return None;
    }
    // Surrounding whitespace is insignificant: `"bytes=0-1 "` seeks.
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start_str, end_str) = spec.split_once('-')?;
    if start_str.is_empty() && end_str.is_empty() {
        return None;
    }
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(start_str) || !digits(end_str) {
        return None;
    }
    if start_str.is_empty() {
        let suffix_len: u64 = end_str.parse().ok()?;
        if suffix_len == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix_len);
        return Some(ByteRange {
            start,
            end: total_len - 1,
        });
    }
    let start: u64 = start_str.parse().ok()?;
    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        let asked: u64 = end_str.parse().ok()?;
        asked.min(total_len - 1)
    };
    if start > end || start >= total_len {
        return None;
    }
    Some(ByteRange { start, end })
}

/// The `Range` header as text. One that is not visible ASCII reads as an
/// empty value, which no range matches (416).
pub fn range_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::RANGE)
        .map(|value| value.to_str().unwrap_or(""))
}

/// Cache policy for direct (untranscoded) authenticated audio responses.
pub const DIRECT_CACHE_CONTROL: &str = "private, no-cache";

/// Join all values of `name` per RFC 9110 Section 5.3. When `fail_closed_empty`
/// is true, any non-ASCII value collapses to `Some("")` (failing `If-Match` to
/// 412); when false, non-ASCII drops the header (preventing false `304`).
fn joined_header<'a>(
    headers: &'a HeaderMap,
    name: header::HeaderName,
    fail_closed_empty: bool,
) -> Option<Cow<'a, str>> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    let Ok(first_str) = first.to_str() else {
        return fail_closed_empty.then_some(Cow::Borrowed(""));
    };
    let Some(second) = values.next() else {
        return Some(Cow::Borrowed(first_str));
    };
    let Ok(second_str) = second.to_str() else {
        return fail_closed_empty.then_some(Cow::Borrowed(""));
    };
    let mut joined = String::with_capacity(first_str.len() + 2 + second_str.len());
    joined.push_str(first_str);
    joined.push_str(", ");
    joined.push_str(second_str);
    for value in values {
        let Ok(text) = value.to_str() else {
            return fail_closed_empty.then_some(Cow::Borrowed(""));
        };
        joined.push_str(", ");
        joined.push_str(text);
    }
    Some(Cow::Owned(joined))
}

/// The `If-Match` header(s) as text, joining multiple `If-Match` header lines
/// per RFC 9110 Section 5.3. Any non-ASCII value fails closed to an empty
/// string, which never matches a strong entity-tag (412).
pub fn if_match_header(headers: &HeaderMap) -> Option<Cow<'_, str>> {
    joined_header(headers, header::IF_MATCH, true)
}

/// The `If-None-Match` header(s) as text, joining multiple header lines per
/// RFC 9110 Section 5.3. Any non-ASCII value is ignored so it never falsely
/// triggers `304 Not Modified`.
pub fn if_none_match_header(headers: &HeaderMap) -> Option<Cow<'_, str>> {
    joined_header(headers, header::IF_NONE_MATCH, false)
}

/// The `If-Range` header as text. Non-ASCII bytes read as an empty string,
/// which never matches a strong entity-tag (falls back to 200 full file).
pub fn if_range_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::IF_RANGE)
        .map(|value| value.to_str().unwrap_or(""))
}

/// Conditional request headers affecting direct-play framing.
#[derive(Debug, Clone, Default)]
pub struct StreamConditions<'a> {
    /// `Range` header, if present.
    pub range: Option<&'a str>,
    /// `If-Match` header(s), joined per RFC 9110 Section 5.3 if present.
    pub if_match: Option<Cow<'a, str>>,
    /// `If-None-Match` header(s), joined per RFC 9110 Section 5.3 if present.
    pub if_none_match: Option<Cow<'a, str>>,
    /// `If-Range` header, if present.
    pub if_range: Option<&'a str>,
}

impl<'a> StreamConditions<'a> {
    /// Extract `Range`, `If-Match`, `If-None-Match`, and `If-Range` from HTTP
    /// request headers.
    pub fn from_headers(headers: &'a HeaderMap) -> Self {
        Self {
            range: range_header(headers),
            if_match: if_match_header(headers),
            if_none_match: if_none_match_header(headers),
            if_range: if_range_header(headers),
        }
    }
}

/// Compute a strong quoted `ETag` from an already-opened file's `fstat`
/// metadata (`"ino-len-mtime_ns"` in hex).
pub(crate) fn file_etag(metadata: &std::fs::Metadata) -> String {
    let len = metadata.len();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let ino = metadata.ino();
        let mtime_ns = i128::from(metadata.mtime())
            .saturating_mul(1_000_000_000)
            .saturating_add(i128::from(metadata.mtime_nsec()));
        format!("\"{ino:x}-{len:x}-{:x}\"", mtime_ns as u128)
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0u128, |span| span.as_nanos());
        format!("\"0-{len:x}-{mtime_ns:x}\"")
    }
}

/// Strong RFC 9110 entity-tag: `"..."` with no `W/` prefix and no interior `"`.
fn is_strong_etag(tag: &str) -> bool {
    tag.len() >= 2
        && tag.starts_with('"')
        && tag.ends_with('"')
        && !tag[1..tag.len() - 1].contains('"')
}

/// Quoted opaque-tag for weak comparison (RFC 9110 Section 8.8.3.2): accepts a
/// strong `"..."` tag or a weak `W/"..."` tag (exact uppercase `W/` prefix).
fn opaque_etag(tag: &str) -> Option<&str> {
    let rest = tag.strip_prefix("W/").unwrap_or(tag);
    is_strong_etag(rest).then_some(rest)
}

/// Scan a comma-separated list of entity-tags respecting quoted strings.
fn any_etag_in_list(trimmed: &str, mut predicate: impl FnMut(&str) -> bool) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut in_quotes = false;
        while i < bytes.len() {
            match bytes[i] {
                b'"' => {
                    in_quotes = !in_quotes;
                    i += 1;
                }
                b',' if !in_quotes => break,
                _ => i += 1,
            }
        }
        if predicate(trimmed[start..i].trim()) {
            return true;
        }
    }
    false
}

/// Evaluate RFC 9110 Section 13.1.1 `If-Match` using strong comparison.
/// Returns `true` when the request may proceed, `false` when it must answer 412.
pub fn if_match_satisfied(header: Option<&str>, current_etag: Option<&str>) -> bool {
    let Some(raw) = header else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed == "*" {
        return true;
    }
    let Some(current) = current_etag.filter(|tag| is_strong_etag(tag)) else {
        return false;
    };
    any_etag_in_list(trimmed, |item| is_strong_etag(item) && item == current)
}

/// Evaluate RFC 9110 Section 13.1.2 `If-None-Match` using weak comparison.
/// Returns `true` when the representation is unmodified (answer `304 Not Modified`).
pub fn if_none_match_matches(header: Option<&str>, current_etag: Option<&str>) -> bool {
    let Some(raw) = header else {
        return false;
    };
    let Some(current) = current_etag.and_then(opaque_etag) else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed == "*" {
        return true;
    }
    any_etag_in_list(trimmed, |item| opaque_etag(item) == Some(current))
}

/// Evaluate RFC 9110 Section 13.1.5 `If-Range` using strong comparison.
/// Returns `true` when a `Range` header may be honoured; `false` when `Range`
/// must be ignored and the full 200 representation returned instead.
pub fn if_range_matches(header: Option<&str>, current_etag: Option<&str>) -> bool {
    let Some(raw) = header else {
        return true;
    };
    let trimmed = raw.trim();
    if !is_strong_etag(trimmed) {
        return false;
    }
    let Some(current) = current_etag.filter(|tag| is_strong_etag(tag)) else {
        return false;
    };
    trimmed == current
}

/// A framed stream answer: status, framing headers and body.
#[derive(Debug)]
pub struct Framed {
    /// 200 or 206.
    pub status: StatusCode,
    /// `Content-Type`, `Accept-Ranges`, and `Content-Length` and
    /// `Content-Range` where they apply; a transcode adds `Cache-Control`.
    pub headers: HeaderMap,
    /// What to send.
    pub body: FramedBody,
}

/// The body of a [`Framed`] answer. A stream carries the open's direct
/// lease inside, so the slot stays held until the last byte is sent or
/// the client goes away.
pub enum FramedBody {
    /// Nothing (HEAD, or a transcode HEAD answered without ffmpeg).
    Empty,
    /// Bytes already in memory, sent whole.
    Bytes(Vec<u8>),
    /// Bytes read as the response goes out.
    Stream(ChunkStream),
}

impl std::fmt::Debug for FramedBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("Empty"),
            Self::Bytes(bytes) => write!(f, "Bytes({} bytes)", bytes.len()),
            Self::Stream(_) => f.write_str("Stream"),
        }
    }
}

/// Frame one opened object for the wire, the same way on every stream
/// route. A direct object honours one `Range` (206) or answers whole (200);
/// any other range, multi-range included, is
/// [`StreamError::Unsatisfiable`], which each protocol renders as its own
/// 416. A transcode is 200 with no ranges and no caching, sized only when
/// `want_estimate` and the engine estimated it. HEAD gets GET's status and
/// headers with no body.
pub fn frame(
    media: StreamMedia,
    conditions: StreamConditions<'_>,
    head_only: bool,
    _want_estimate: bool,
) -> Result<Framed, StreamError> {
    let StreamMedia {
        content_type,
        total_len,
        transcoded,
        estimated_len: _,
        etag,
        body,
        lease,
    } = media;
    // RFC 9110 Section 13.1.1: evaluate `If-Match` before `If-None-Match` and `Range`.
    if !if_match_satisfied(conditions.if_match.as_deref(), etag.as_deref()) {
        return Err(StreamError::PreconditionFailed);
    }
    let hold = move |chunks: ChunkStream| match lease {
        Some(lease) => lease.hold(chunks),
        None => chunks,
    };
    let mut headers = HeaderMap::new();
    // No Content-Encoding: Firefox would not seek an encoded body. The
    // compression layer leaves every framed answer alone, since each one
    // carries Accept-Ranges.
    if transcoded {
        headers.insert(header::CONTENT_TYPE, upstream_content_type(&content_type));
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        // Live transcodes never emit Content-Length (RFC 9110 Section 8.6):
        // framing as a stream keeps chunked transfer encoding even for canned
        // test bodies and omits Content-Length on HEAD.
        let body = if head_only {
            FramedBody::Empty
        } else {
            match body {
                MediaBody::Bytes(bytes) => FramedBody::Stream(hold(
                    futures_util::stream::once(async move { Ok(bytes) }).boxed(),
                )),
                MediaBody::Chunks(chunks) => FramedBody::Stream(hold(chunks)),
                MediaBody::OpenFile(file) => {
                    FramedBody::Stream(hold(open_file_range(file, 0, total_len)))
                }
                MediaBody::Spans(open) => FramedBody::Stream(hold(open(0, total_len))),
                MediaBody::Empty => FramedBody::Empty,
            }
        };
        return Ok(Framed {
            status: StatusCode::OK,
            headers,
            body,
        });
    }
    // RFC 9110 Section 13.1.2: weak-compare `If-None-Match` on non-ranged direct
    // requests; release the lease immediately and omit entity framing headers.
    if conditions.range.is_none()
        && if_none_match_matches(conditions.if_none_match.as_deref(), etag.as_deref())
    {
        drop(hold);
        drop(body);
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(DIRECT_CACHE_CONTROL),
        );
        if let Some(ref tag) = etag
            && let Ok(value) = HeaderValue::from_str(tag)
        {
            headers.insert(header::ETAG, value);
        }
        return Ok(Framed {
            status: StatusCode::NOT_MODIFIED,
            headers,
            body: FramedBody::Empty,
        });
    }
    headers.insert(header::CONTENT_TYPE, upstream_content_type(&content_type));
    // RFC 9110 Section 13.1.5: an `If-Range` mismatch ignores `Range` and
    // returns the full 200 representation even if `Range` would be 416.
    let effective_range = if if_range_matches(conditions.if_range, etag.as_deref()) {
        conditions.range
    } else {
        None
    };
    let span = DirectSpan::for_request(effective_range, total_len)
        .ok_or(StreamError::Unsatisfiable { total_len })?;
    span.write_headers(&mut headers);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(DIRECT_CACHE_CONTROL),
    );
    if let Some(ref tag) = etag
        && let Ok(value) = HeaderValue::from_str(tag)
    {
        headers.insert(header::ETAG, value);
    }
    let body = if head_only {
        FramedBody::Empty
    } else {
        direct_body(body, span.start, span.len, hold)?
    };
    Ok(Framed {
        status: span.status(),
        headers,
        body,
    })
}

/// The bytes a direct (untranscoded) response sends: the whole object, or
/// the one span a `Range` header asked for. [`frame`], the Subsonic stream
/// and download routes and local file downloads all frame their bodies
/// with this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectSpan {
    /// First byte sent.
    pub start: u64,
    /// Bytes sent.
    pub len: u64,
    /// Length of the whole object.
    pub total_len: u64,
    /// True when answering a satisfiable range (206).
    pub partial: bool,
}

impl DirectSpan {
    /// Apply the [`parse_range`] rules to an optional `Range` header. No
    /// header sends everything. `None` means 416, a multi-range ask
    /// included.
    pub fn for_request(range: Option<&str>, total_len: u64) -> Option<Self> {
        let Some(text) = range else {
            return Some(Self {
                start: 0,
                len: total_len,
                total_len,
                partial: false,
            });
        };
        parse_range(text, total_len).map(|resolved| Self {
            start: resolved.start,
            len: resolved.end - resolved.start + 1,
            total_len,
            partial: true,
        })
    }

    /// 206 for a range, else 200.
    pub fn status(&self) -> StatusCode {
        if self.partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        }
    }

    /// `Accept-Ranges`, `Content-Length`, and `Content-Range` on a 206.
    pub fn write_headers(&self, headers: &mut HeaderMap) {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(self.len));
        if self.partial {
            let last = self.start + self.len.saturating_sub(1);
            if let Ok(value) =
                HeaderValue::from_str(&format!("bytes {}-{last}/{}", self.start, self.total_len))
            {
                headers.insert(header::CONTENT_RANGE, value);
            }
        }
    }
}

/// `len` bytes from `start` of a direct object's body, holding `lease`
/// until a streamed body ends. For a caller that framed the span itself
/// with [`DirectSpan`].
pub fn read_span(
    body: MediaBody,
    lease: Option<super::leases::OwnedDirectLease>,
    start: u64,
    len: u64,
) -> Result<FramedBody, StreamError> {
    direct_body(body, start, len, move |chunks| match lease {
        Some(lease) => lease.hold(chunks),
        None => chunks,
    })
}

/// Body for `len` bytes of a direct object starting at `start`.
fn direct_body(
    body: MediaBody,
    start: u64,
    len: u64,
    hold: impl FnOnce(ChunkStream) -> ChunkStream,
) -> Result<FramedBody, StreamError> {
    match body {
        MediaBody::Bytes(bytes) => {
            let from = usize::try_from(start).unwrap_or(usize::MAX);
            let to = usize::try_from(len)
                .ok()
                .and_then(|len| from.checked_add(len))
                .unwrap_or(usize::MAX);
            if from == 0 && to == bytes.len() {
                return Ok(FramedBody::Bytes(bytes));
            }
            let slice = bytes
                .get(from..to)
                .ok_or_else(|| StreamError::internal("engine short-read the ranged object"))?;
            Ok(FramedBody::Bytes(slice.to_vec()))
        }
        MediaBody::OpenFile(file) => {
            Ok(FramedBody::Stream(hold(open_file_range(file, start, len))))
        }
        MediaBody::Spans(open) => Ok(FramedBody::Stream(hold(open(start, len)))),
        MediaBody::Empty if len == 0 => Ok(FramedBody::Empty),
        MediaBody::Chunks(_) | MediaBody::Empty => {
            Err(StreamError::internal("engine returned no direct body"))
        }
    }
}

/// Read size of one file chunk.
const FILE_CHUNK: u64 = 64 * 1024;

/// Read up to `min(remaining, FILE_CHUNK)` bytes into uninitialized capacity
/// via `read_buf`, avoiding a 64 KiB zero-fill on every chunk.
async fn read_file_chunk(file: &mut tokio::fs::File, remaining: u64) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let want = usize::try_from(remaining.min(FILE_CHUNK)).unwrap_or(0);
    let mut buf = Vec::with_capacity(want);
    let read = file.take(want as u64).read_buf(&mut buf).await?;
    if read == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "file ended before the advertised length",
        ));
    }
    Ok(buf)
}

/// Stream `len` bytes from an already-opened file handle starting at `start`.
/// Keeps the original open inode across concurrent path renames or unlinks.
/// A file that ends early fails the stream instead of sending short.
pub fn open_file_range(file: std::fs::File, start: u64, len: u64) -> ChunkStream {
    use tokio::io::AsyncSeekExt as _;

    struct Cursor {
        file: tokio::fs::File,
        start: u64,
        seeked: bool,
        remaining: u64,
    }
    async fn next(mut cursor: Cursor) -> std::io::Result<(Vec<u8>, Cursor)> {
        if !cursor.seeked {
            cursor
                .file
                .seek(std::io::SeekFrom::Start(cursor.start))
                .await?;
            cursor.seeked = true;
        }
        let buf = read_file_chunk(&mut cursor.file, cursor.remaining).await?;
        cursor.remaining = cursor.remaining.saturating_sub(buf.len() as u64);
        Ok((buf, cursor))
    }
    let cursor = Cursor {
        file: tokio::fs::File::from_std(file),
        start,
        seeked: start == 0,
        remaining: len,
    };
    futures_util::stream::unfold(Some(cursor), |state| async move {
        let cursor = state.filter(|cursor| cursor.remaining > 0)?;
        Some(match next(cursor).await {
            Ok((buf, cursor)) => (Ok(buf), Some(cursor)),
            Err(error) => (Err(error), None),
        })
    })
    .fuse()
    .boxed()
}

/// Stream `len` bytes of `located` from `start`. The file is opened, beneath
/// its folder, when the stream is first polled. A file that ends early
/// fails the stream instead of sending short.
pub fn file_range(located: LocatedFile, start: u64, len: u64) -> ChunkStream {
    use tokio::io::AsyncSeekExt as _;

    struct Cursor {
        located: LocatedFile,
        file: Option<tokio::fs::File>,
        start: u64,
        remaining: u64,
    }
    async fn next(mut cursor: Cursor) -> std::io::Result<(Vec<u8>, Cursor)> {
        let mut file = match cursor.file.take() {
            Some(file) => file,
            None => {
                let located = cursor.located.clone();
                let opened = tokio::task::spawn_blocking(move || located.open())
                    .await
                    .map_err(std::io::Error::other)??;
                let mut file = tokio::fs::File::from_std(opened);
                file.seek(std::io::SeekFrom::Start(cursor.start)).await?;
                file
            }
        };
        let buf = read_file_chunk(&mut file, cursor.remaining).await?;
        cursor.remaining = cursor.remaining.saturating_sub(buf.len() as u64);
        cursor.file = Some(file);
        Ok((buf, cursor))
    }
    let cursor = Cursor {
        located,
        file: None,
        start,
        remaining: len,
    };
    futures_util::stream::unfold(Some(cursor), |state| async move {
        let cursor = state.filter(|cursor| cursor.remaining > 0)?;
        Some(match next(cursor).await {
            Ok((buf, cursor)) => (Ok(buf), Some(cursor)),
            Err(error) => (Err(error), None),
        })
    })
    .fuse()
    .boxed()
}

/// Upstream content type, infallible: remotes resolve their own type, and an
/// unparseable one must not 500 the stream, so it falls back to `audio/mpeg`.
fn upstream_content_type(content_type: &str) -> HeaderValue {
    HeaderValue::from_str(content_type).unwrap_or_else(|_| HeaderValue::from_static("audio/mpeg"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn transcode_media() -> StreamMedia {
        let bytes = b"fake-transcoded-mp3-bytes".to_vec();
        StreamMedia {
            content_type: "audio/mpeg".to_owned(),
            total_len: 0,
            transcoded: true,
            estimated_len: Some(bytes.len() as u64),
            etag: None,
            body: MediaBody::Bytes(bytes),
            lease: None,
        }
    }

    #[test]
    fn transcode_omits_content_length_even_with_estimate() {
        for want_estimate in [true, false] {
            let framed = frame(
                transcode_media(),
                StreamConditions::default(),
                false,
                want_estimate,
            )
            .expect("frames");
            assert_eq!(framed.headers.get(header::CONTENT_LENGTH), None);
            assert_eq!(
                framed.headers.get(header::ACCEPT_RANGES),
                Some(&HeaderValue::from_static("none"))
            );
            assert_eq!(
                framed.headers.get(header::CACHE_CONTROL),
                Some(&HeaderValue::from_static("no-store"))
            );
            assert!(matches!(framed.body, FramedBody::Stream(_)));
        }

        let head =
            frame(transcode_media(), StreamConditions::default(), true, true).expect("frames");
        assert_eq!(head.headers.get(header::CONTENT_LENGTH), None);
        assert!(matches!(head.body, FramedBody::Empty));
    }

    #[tokio::test]
    async fn direct_if_none_match_returns_304_and_releases_lease() {
        let gate = Arc::new(super::super::leases::DirectGate::new());
        let lease = gate.acquire_owned("u1").await.expect("slot");
        let media = StreamMedia {
            content_type: "audio/mpeg".to_owned(),
            total_len: 5,
            transcoded: false,
            estimated_len: None,
            etag: Some("\"abc-5-1\"".to_owned()),
            body: MediaBody::Bytes(b"hello".to_vec()),
            lease: Some(lease),
        };
        let framed = frame(
            media,
            StreamConditions {
                if_none_match: Some(Cow::Borrowed("W/\"abc-5-1\"")),
                ..StreamConditions::default()
            },
            false,
            false,
        )
        .expect("304 frames");
        assert_eq!(framed.status, StatusCode::NOT_MODIFIED);
        assert_eq!(framed.headers.get(header::CONTENT_LENGTH), None);
        assert_eq!(framed.headers.get(header::CONTENT_TYPE), None);
        assert_eq!(
            framed.headers.get(header::ETAG),
            Some(&HeaderValue::from_static("\"abc-5-1\""))
        );
        assert_eq!(
            framed.headers.get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static(DIRECT_CACHE_CONTROL))
        );
        assert!(matches!(framed.body, FramedBody::Empty));
        assert_eq!(gate.active(), 0, "304 must release lease immediately");
    }

    #[tokio::test]
    async fn the_lease_lasts_until_the_framed_stream_is_gone() {
        let gate = Arc::new(super::super::leases::DirectGate::new());
        let lease = gate.acquire_owned("u1").await.expect("slot");
        let media = StreamMedia {
            content_type: "audio/mpeg".to_owned(),
            total_len: 3,
            transcoded: false,
            estimated_len: None,
            etag: None,
            body: MediaBody::Spans(Box::new(|_, _| {
                futures_util::stream::iter(vec![Ok(b"ab".to_vec()), Ok(b"c".to_vec())]).boxed()
            })),
            lease: Some(lease),
        };
        let framed = frame(media, StreamConditions::default(), false, false).expect("frames");
        assert_eq!(gate.active(), 1, "held while the body waits");
        let FramedBody::Stream(mut chunks) = framed.body else {
            panic!("a span streams");
        };
        let mut read = Vec::new();
        while let Some(chunk) = chunks.next().await {
            read.extend(chunk.expect("reads"));
        }
        assert_eq!(read, b"abc");
        drop(chunks);
        assert_eq!(gate.active(), 0, "released once the stream is done");
    }

    #[test]
    fn range_matrix_matches_v2() {
        let total = 100;
        assert_eq!(
            parse_range("bytes=0-9", total),
            Some(ByteRange { start: 0, end: 9 })
        );
        assert_eq!(
            parse_range("bytes=90-", total),
            Some(ByteRange { start: 90, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=-10", total),
            Some(ByteRange { start: 90, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=-1000", total),
            Some(ByteRange { start: 0, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=0-9999", total),
            Some(ByteRange { start: 0, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=99-99", total),
            Some(ByteRange { start: 99, end: 99 })
        );
        for bad in [
            "bytes=100-",
            "bytes=50-40",
            "bytes=-0",
            "bytes=-",
            "bytes=",
            "bytes=abc",
            "bytes=0-1,2-3",
            "items=0-9",
            "bytes=0 - 9",
            "",
        ] {
            assert_eq!(parse_range(bad, total), None, "{bad:?}");
        }
        assert_eq!(parse_range("bytes=0-", 0), None);
        assert_eq!(parse_range("bytes=-5", 0), None);
    }

    #[test]
    fn if_match_joins_multiple_headers_and_fails_closed_on_non_ascii() {
        let mut headers = HeaderMap::new();
        headers.append(header::IF_MATCH, HeaderValue::from_static("\"other\""));
        headers.append(header::IF_MATCH, HeaderValue::from_static("\"match-me\""));
        let joined = if_match_header(&headers).expect("joined header");
        assert!(if_match_satisfied(Some(&joined), Some("\"match-me\"")));
        assert!(!if_match_satisfied(Some(&joined), Some("\"nope\"")));

        // Any non-ASCII value in a multi-header If-Match must fail closed.
        let mut bad = HeaderMap::new();
        bad.append(header::IF_MATCH, HeaderValue::from_static("\"match-me\""));
        bad.append(
            header::IF_MATCH,
            HeaderValue::from_bytes(b"\"\xff\"").expect("raw header bytes"),
        );
        let bad_val = if_match_header(&bad).expect("present bad header");
        assert!(!if_match_satisfied(Some(&bad_val), Some("\"match-me\"")));
    }

    #[test]
    fn transcode_if_match_wildcard_passes_and_specific_etag_fails_412() {
        let mut star = HeaderMap::new();
        star.insert(header::IF_MATCH, HeaderValue::from_static("*"));
        let ok = frame(
            transcode_media(),
            StreamConditions::from_headers(&star),
            false,
            false,
        );
        assert!(ok.is_ok(), "If-Match: * must succeed for transcodes");

        let mut specific = HeaderMap::new();
        specific.insert(header::IF_MATCH, HeaderValue::from_static("\"any-tag\""));
        let err = frame(
            transcode_media(),
            StreamConditions::from_headers(&specific),
            false,
            false,
        );
        assert!(
            matches!(err, Err(StreamError::PreconditionFailed)),
            "specific If-Match on a transcode with no ETag must return 412, got {err:?}"
        );
    }
}
