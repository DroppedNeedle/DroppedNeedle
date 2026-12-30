//! SABnzbd error taxonomy, NZB grab/fetch errors, and URL/query secret redaction.

use thiserror::Error;

use crate::client_error::ClientError;
use droppedneedle_providers::newznab::{MAX_NZB_BYTES, NewznabClient};

/// The most one SABnzbd API answer may weigh. The largest are the queue
/// and a 50-job history page. At a few kilobytes a job, and tens for one
/// with a long unpack log, a real answer is a few megabytes at worst.
/// Those sizes are an estimate, not a measurement.
pub const MAX_SABNZBD_BODY_BYTES: usize = 16 * 1024 * 1024;

/// A SABnzbd call that failed. HTTP, transport, key and decode failures
/// are a [`ClientError`]; the rest are SABnzbd's own outcomes.
#[derive(Debug, Clone, Error)]
pub enum SabnzbdError {
    /// The call failed the way any client call can. A refused key comes
    /// as HTTP 200 with "API Key Incorrect" or "API Key Required" in
    /// either error form (SABnzbd 5.0.4), so it is matched by text. The
    /// transport detail never holds the request URL, which carries the
    /// API key.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// SABnzbd answered an API-level error other than a refused key (both
    /// wire forms).
    #[error("{0}")]
    Api(String),
    /// The indexer answered the NZB fetch with an HTTP error, so handing
    /// SABnzbd the same URL cannot help.
    #[error("the indexer answered HTTP {status} for the NZB")]
    NzbRefused {
        /// The indexer's status code.
        status: u16,
    },
    /// The indexer no longer has the release (code 300, HTTP 404 or 410):
    /// the same link can never answer, so the release is blocklisted.
    #[error("the indexer no longer has this release")]
    NzbGone,
    /// The indexer is at its grab cap or asked us to slow down; the release
    /// is fine, so nothing is held against it.
    #[error("the indexer is limiting NZB grabs")]
    NzbPaced {
        /// Seconds until it takes grabs again, when known.
        retry_after: Option<u64>,
    },
    /// The indexer's NZB passed [`MAX_NZB_BYTES`].
    #[error("the NZB is larger than {} MB and was not fetched", MAX_NZB_BYTES / (1024 * 1024))]
    NzbTooLarge,
    /// Two jobs matched one handle; refusing to guess.
    #[error("SABnzbd returned an ambiguous job identity")]
    AmbiguousIdentity,
    /// The add succeeded on the wire but carried no `nzo_id`, or a grab
    /// whose address the hop rules refused was never handed over.
    #[error("SABnzbd rejected the NZB (no nzo_id returned)")]
    RejectedNzb,
    /// The addurl fallback got the same empty envelope.
    #[error("SABnzbd rejected the NZB URL (no nzo_id returned)")]
    RejectedNzbUrl,
    /// Enqueue without an NZB URL is meaningless for Usenet.
    #[error("enqueue requires an nzb_url for the usenet source")]
    MissingNzbUrl,
    /// SABnzbd refused the host name in the address it was called on: the
    /// name is missing from its host whitelist. Not a key problem.
    #[error(
        "SABnzbd refused the name in this address. Add it to SABnzbd's host whitelist (Config > Special)."
    )]
    HostNotWhitelisted,
}

/// What SABnzbd's 403 body says when the name in the address is not on its
/// host whitelist (5.0.4: "Access denied - Hostname verification failed").
pub const HOSTNAME_REFUSED: &str = "Hostname verification failed";

impl SabnzbdError {
    /// Whether this failure means bad credentials.
    pub fn is_auth(&self) -> bool {
        matches!(self, SabnzbdError::Client(error) if error.is_auth())
    }
}

/// How a release's NZB is fetched.
#[derive(Debug, Clone, Copy)]
pub enum NzbGrab<'a> {
    /// Through the release's indexer client, which paces the grab and
    /// counts it against the indexer's grab cap.
    Indexer(&'a NewznabClient),
    /// From the link itself (a Prowlarr or plugin release), through
    /// [`SabnzbdClient::fetch_nzb`].
    Direct,
}

/// NZB fetch failure, classified so the enqueue path can decide: only a
/// no-response transport failure falls back to addurl; a refused address or
/// hop, a definitive indexer HTTP error or a content rejection never does.
#[derive(Debug, Clone, Error)]
pub enum NzbFetchError {
    /// No response at all (DNS/refused/timeout): addurl may help. The
    /// detail never holds the enclosure URL, which carries the indexer key.
    #[error("NZB fetch failed: {0}")]
    Transport(String),
    /// The indexer answered with HTTP 4xx/5xx: handing the same URL to
    /// SABnzbd cannot help.
    #[error("NZB fetch returned HTTP {status}")]
    Definitive {
        /// Status code.
        status: u16,
        /// Body snippet.
        snippet: String,
    },
    /// The indexer no longer has the release: HTTP 404 or 410, or an
    /// `<error code="300">` answer under any status but a refusal of the
    /// key or a rate limit. Never addurl'd.
    #[error("the indexer no longer has this release")]
    Gone,
    /// The indexer answered with a non-NZB body (an error/limit page):
    /// a deterministic rejection, blocklist-worthy, never addurl'd.
    #[error("indexer returned a non-NZB body (likely an error/limit page), not an NZB")]
    ContentRejection {
        /// Status code.
        status: u16,
        /// Response content type, when present.
        content_type: Option<String>,
        /// Body snippet.
        snippet: String,
    },
    /// The indexer's cap or pace turned the grab down. Handing the URL to
    /// SABnzbd would spend a grab the indexer already said no to.
    #[error("NZB grab is paced")]
    Paced {
        /// Seconds until it takes grabs again, when known.
        retry_after: Option<u64>,
    },
    /// The NZB passed [`MAX_NZB_BYTES`]. The indexer answered, so SABnzbd
    /// is not handed the URL either.
    #[error("the NZB is larger than {} MB", MAX_NZB_BYTES / (1024 * 1024))]
    TooLarge,
    /// The address is not one a grab may take: not http or https, carrying
    /// credentials, a private hop from a public peer, or a redirect the
    /// grab rule refuses. The URL is never handed to the download client.
    #[error("the NZB address is not allowed: {0}")]
    Refused(&'static str),
}

/// Query keys whose value is scrubbed, with whether the key must start a
/// word. Each is one a client here sends or a recorded response shows:
/// - `apikey`: the Newznab client's own parameter, SABnzbd's, and the
///   download URL Prowlarr returns (`?apikey=...&link=...`);
/// - `api_key`: the underscore spelling;
/// - `r`: DrunkenSlug's per-user key in the recorded feed's enclosures
///   (`...nzb&i=1&r=KEY`), anchored so `error=` and the like pass;
/// - `link`: the other value in Prowlarr's download URL, an opaque
///   per-download token. What it encodes is not verified, so it is
///   scrubbed with the key. Anchored like `r`;
/// - `nzbkey` and `nzb_key`: SABnzbd's add-only key;
/// - `password` and `pass`: a login carried in a query or a JSON answer.
///   `pass` is anchored so `bypass=` passes.
///
/// `i=` (DrunkenSlug's user id) stays visible. An unanchored key also
/// matches as the end of a longer JSON member name (`"sabnzbd_apikey"`).
const SECRET_QUERY_KEYS: [(&str, bool); 8] = [
    ("api_key", false),
    ("apikey", false),
    ("nzb_key", false),
    ("nzbkey", false),
    ("password", false),
    ("pass", true),
    ("link", true),
    ("r", true),
];

/// Shortest URL path segment read as a key. Indexer keys seen so far are
/// 32 characters; a shorter path part (`getnzb`, `api`, a numeric id) is
/// left alone.
const PATH_KEY_MIN_LEN: usize = 20;

/// Scrub credentials from text SABnzbd or an indexer sent back: the
/// Newznab enclosure URL carries the indexer's key and either may echo it.
/// A [`SECRET_QUERY_KEYS`] value is scrubbed as `key=value`, percent-encoded
/// as `key%3Dvalue` (a URL nested in another's query) and as a JSON member
/// `"key": "value"`, also with its quotes escaped (`\"key\": \"value\"`,
/// JSON inside a JSON string). In an `http(s)` URL (slashes escaped as
/// `\/` or not), a password in the authority (`user:password@host`) is
/// scrubbed, and so is a path segment that looks like a key (long, letters
/// and digits), as an indexer may put its key in the path
/// (`/fetch/<id>/<key>`). Matched without a regex dependency. A body is
/// scrubbed whole before it is cut short, so a cut cannot leave half a key
/// unmatched.
pub fn redact_query_secrets(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    // Inside an `http(s)` URL, before its query or fragment.
    let mut in_url_path = false;
    while index < bytes.len() {
        if let Some((kept, end)) = secret_value_at(bytes, index) {
            out.push_str(&text[index..index + kept]);
            out.push_str("***");
            index = end;
        } else if let Some(scheme_end) = url_scheme_end(bytes, index) {
            out.push_str(&text[index..scheme_end]);
            index = scheme_end;
            if let Some((password, at)) = userinfo_password(bytes, index) {
                out.push_str(&text[index..password]);
                out.push_str("***");
                index = at;
            }
            in_url_path = true;
        } else if let Some(end) = path_key_end(bytes, index).filter(|_| in_url_path) {
            out.push_str("***");
            index = end;
        } else {
            let ch = text[index..].chars().next().unwrap_or('\u{FFFD}');
            if matches!(ch, '?' | '#' | '"' | '\'' | '<' | '>') || ch.is_whitespace() {
                in_url_path = false;
            }
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    out
}

/// A secret key at `index`, case-insensitive: how many bytes of key text
/// to keep and where its value ends. A key that must start a word does
/// not match after an identifier char; a percent-encoded `&`, `?` or `;`
/// before it starts a word too.
fn secret_value_at(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    let rest = &bytes[index..];
    let encoded_separator = index >= 3
        && [b"%26".as_slice(), b"%3F", b"%3B"]
            .iter()
            .any(|separator| starts_with_ignore_case(&bytes[index - 3..], separator));
    let starts_word = index == 0
        || encoded_separator
        || !matches!(bytes[index - 1], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_');
    SECRET_QUERY_KEYS.iter().find_map(|(key, anchored)| {
        let key = key.as_bytes();
        if rest.len() <= key.len() || !rest[..key.len()].eq_ignore_ascii_case(key) {
            return None;
        }
        if *anchored && !starts_word {
            return None;
        }
        let after = index + key.len();
        if bytes[after] == b'=' {
            return Some((key.len() + 1, query_value_end(bytes, after + 1)));
        }
        if starts_with_ignore_case(&bytes[after..], b"%3D") {
            return Some((key.len() + 3, query_value_end(bytes, after + 3)));
        }
        // A JSON member: `"key"` (or `\"key\"`), a colon, then the value.
        if !json_name_opens_before(bytes, index, *anchored) {
            return None;
        }
        let closing = quote_len(bytes, after)?;
        let colon = skip_space(bytes, after + closing);
        if bytes.get(colon) != Some(&b':') {
            return None;
        }
        let start = skip_space(bytes, colon + 1);
        if let Some(quote) = quote_len(bytes, start) {
            let value = start + quote;
            let end = if quote == 2 {
                escaped_string_end(bytes, value)
            } else {
                json_string_end(bytes, value)
            };
            return Some((value - index, end));
        }
        let end = start
            + bytes[start..]
                .iter()
                .take_while(|byte| {
                    !matches!(byte, b',' | b'}' | b']' | b'\\') && !byte.is_ascii_whitespace()
                })
                .count();
        Some((start - index, end))
    })
}

/// End of a query value: `&` (plain or as `%26`), a quote, a backslash
/// (an escaped quote) or whitespace.
fn query_value_end(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len()
        && !matches!(bytes[index], b'&' | b'\'' | b'"' | b'\\')
        && !bytes[index].is_ascii_whitespace()
        && !starts_with_ignore_case(&bytes[index..], b"%26")
    {
        index += 1;
    }
    index
}

/// Where the quote closing a JSON string whose text starts at `index` is.
fn json_string_end(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index] != b'"' {
        index += if bytes[index] == b'\\' { 2 } else { 1 };
    }
    index.min(bytes.len())
}

/// Where an escaped JSON string (`\"...\"`) whose text starts at `index`
/// ends: at the next `\"`, or at a bare `"` should the escaping stop.
fn escaped_string_end(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index] != b'"' {
        if bytes[index] == b'\\' && bytes.get(index + 1) == Some(&b'"') {
            return index;
        }
        index += 1;
    }
    index
}

/// The length of a JSON quote at `index`: 1 for `"`, 2 for an escaped `\"`.
fn quote_len(bytes: &[u8], index: usize) -> Option<usize> {
    match bytes.get(index..) {
        Some([b'"', ..]) => Some(1),
        Some([b'\\', b'"', ..]) => Some(2),
        _ => None,
    }
}

/// True when a JSON member name opens right before `index` or, for an
/// unanchored key, before a run of name characters that ends there.
fn json_name_opens_before(bytes: &[u8], index: usize, anchored: bool) -> bool {
    let mut start = index;
    if !anchored {
        while start > 0
            && matches!(bytes[start - 1], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')
        {
            start -= 1;
        }
    }
    start > 0 && bytes[start - 1] == b'"'
}

fn skip_space(bytes: &[u8], index: usize) -> usize {
    index
        + bytes
            .get(index..)
            .unwrap_or_default()
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count()
}

fn starts_with_ignore_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// When an `http://` or `https://` scheme starts at `index` (its slashes
/// escaped as `\/` or not), where it ends.
fn url_scheme_end(bytes: &[u8], index: usize) -> Option<usize> {
    let rest = &bytes[index..];
    [
        b"https://".as_slice(),
        b"http://".as_slice(),
        br"https:\/\/".as_slice(),
        br"http:\/\/".as_slice(),
    ]
    .into_iter()
    .find(|scheme| starts_with_ignore_case(rest, scheme))
    .map(|scheme| index + scheme.len())
}

/// When the URL authority starting at `index` holds `user:password@`,
/// where the password starts and where its `@` is.
fn userinfo_password(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    let authority = &bytes[index..];
    let len = authority
        .iter()
        .position(|byte| {
            matches!(
                byte,
                b'/' | b'\\' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>'
            ) || byte.is_ascii_whitespace()
        })
        .unwrap_or(authority.len());
    let at = authority[..len].iter().rposition(|byte| *byte == b'@')?;
    let colon = authority[..at].iter().position(|byte| *byte == b':')?;
    Some((index + colon + 1, index + at))
}

/// When a URL path segment that looks like a key starts at `index`, where
/// it ends. Only the segment's letters and digits are taken, so whatever
/// follows them (`&r=...`, `;apikey=...`) is still scanned for keys.
fn path_key_end(bytes: &[u8], index: usize) -> Option<usize> {
    if index == 0 || bytes[index - 1] != b'/' {
        return None;
    }
    let end = index
        + bytes[index..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphanumeric())
            .count();
    let whole = bytes
        .get(end)
        .is_none_or(|byte| !matches!(byte, b'.' | b'-' | b'_' | b'%'));
    (whole && looks_like_key(&bytes[index..end])).then_some(end)
}

fn looks_like_key(segment: &[u8]) -> bool {
    segment.len() >= PATH_KEY_MIN_LEN
        && segment.iter().all(u8::is_ascii_alphanumeric)
        && segment.iter().any(u8::is_ascii_digit)
        && segment.iter().any(u8::is_ascii_alphabetic)
}
