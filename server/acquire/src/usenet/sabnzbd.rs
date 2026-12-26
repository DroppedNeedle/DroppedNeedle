//! SABnzbd download client: enqueue NZBs, track jobs, locate output.
//!
//! [`SabnzbdClient`] is the raw API wrapper (no business logic),
//! verified against SABnzbd 5.0.4: every call appends `output=json` + `apikey`
//! as suffix query params (never headers; Lidarr `SabnzbdProxy`), adds go
//! through `mode=addfile` (multipart POST of fetched + validated NZB bytes),
//! and `mode=addurl` is the enqueue fallback only. [`SabnzbdQueue`] is the
//! download-client layer: pre-enqueue `job_name` correlation, queue→history
//! status walk, storage remap onto the DroppedNeedle downloads mount, and
//! folder-based import source.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::TryStreamExt as _;
use reqwest::Client;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::multipart::{Form, Part};
use thiserror::Error;
use tokio::sync::Mutex;

use super::policy::UsenetPolicy;
use crate::client_error::{ClientError, Service, retry_after};
use crate::http::{check_and_read, join_url, retrying};
use crate::landing::DownloadsFolder;
use crate::landing::confine::{Place, place};
use droppedneedle_kernel::http_client::{
    BodyError, check_web_url, is_public_ip, is_public_lookup_error, read_capped, transport_error,
    url_is_always_blocked_literal, url_is_non_public_literal, web_hop,
};
use droppedneedle_providers::executor::decode_failure;
use droppedneedle_providers::newznab::{NewznabClient, other_error_answer, release_gone};
use droppedneedle_providers::{PayloadKind, ProviderError, RequestPriority};

pub use super::sabnzbd_models::{
    AddResponse, Category, Config, History, HistorySlot, Misc, Queue, QueueSlot,
};
use super::sabnzbd_models::{
    CategoriesReply, ConfigReply, HistoryReply, QueueReply, StatusReply, VersionReply,
};

pub use droppedneedle_providers::newznab::MAX_NZB_BYTES;

/// The most one SABnzbd API answer may weigh. The largest are the queue
/// and a 50-job history page. At a few kilobytes a job, and tens for one
/// with a long unpack log, a real answer is a few megabytes at worst.
/// Those sizes are an estimate, not a measurement.
pub const MAX_SABNZBD_BODY_BYTES: usize = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Errors + credential scrubbing.
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Raw client.
// ---------------------------------------------------------------------------

/// Raw SABnzbd API wrapper. The HTTP clients are injected; the
/// full `apikey` is required (the add-only `nzbkey` can't do
/// queue/history/delete) and is never logged. Debug is hand-written: the
/// key never appears in debug output.
pub struct SabnzbdClient {
    /// The factory's client that follows a redirect only on the same host,
    /// for SABnzbd's API: the key rides in the query.
    http: Client,
    /// The factory's client that follows no redirect, for an NZB fetched
    /// straight from its link: [`Self::fetch_nzb`] checks each hop.
    nzb_http: Client,
    /// The factory's client that follows no redirect and resolves a name
    /// only to a public address, once the grab has come from the internet.
    public_http: Client,
    base_url: String,
    api_key: String,
    max_attempts: u32,
    retry_backoff: Duration,
}

impl std::fmt::Debug for SabnzbdClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SabnzbdClient")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("max_attempts", &self.max_attempts)
            .field("retry_backoff", &self.retry_backoff)
            .finish()
    }
}

impl SabnzbdClient {
    /// Build over the injected clients: `http`, which follows a redirect
    /// only on the same host, for the API, `nzb_http`, which follows no
    /// redirect, for NZB links, and `public_http`, which also resolves only
    /// public addresses once a grab has come from the internet. `base_url`
    /// is the SABnzbd origin (`/api` is appended per call).
    pub fn new(
        http: Client,
        nzb_http: Client,
        public_http: Client,
        base_url: &str,
        api_key: &str,
        max_attempts: u32,
        retry_backoff: Duration,
    ) -> Self {
        SabnzbdClient {
            http,
            nzb_http,
            public_http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            max_attempts: max_attempts.max(1),
            retry_backoff,
        }
    }

    /// Server version string (`mode=version`).
    pub async fn version(&self, timeout: Duration) -> Result<String, SabnzbdError> {
        let reply: VersionReply = self.get(&[("mode", "version")], timeout).await?;
        Ok(reply.version)
    }

    /// Category names for the settings picker (`mode=get_cats`).
    pub async fn get_cats(&self, timeout: Duration) -> Result<Vec<String>, SabnzbdError> {
        let reply: CategoriesReply = self.get(&[("mode", "get_cats")], timeout).await?;
        Ok(reply.categories.into_iter().map(|name| name.0).collect())
    }

    /// Full config: `complete_dir` + categories (`mode=get_config`).
    pub async fn get_config(&self, timeout: Duration) -> Result<Config, SabnzbdError> {
        let reply: ConfigReply = self.get(&[("mode", "get_config")], timeout).await?;
        Ok(reply.config)
    }

    /// Current queue (`mode=queue`).
    pub async fn queue(&self, timeout: Duration) -> Result<Queue, SabnzbdError> {
        let reply: QueueReply = self.get(&[("mode", "queue")], timeout).await?;
        Ok(reply.queue)
    }

    /// History window. `nzo_ids` (exact) or `search` (name substring)
    /// narrow the result so a busy server can't bury the job.
    pub async fn history(
        &self,
        limit: u32,
        search: Option<&str>,
        nzo_ids: Option<&str>,
        timeout: Duration,
    ) -> Result<History, SabnzbdError> {
        let limit_text = limit.to_string();
        let mut params: Vec<(&str, &str)> = vec![("mode", "history"), ("limit", &limit_text)];
        if let Some(ids) = nzo_ids {
            params.push(("nzo_ids", ids));
        }
        if let Some(query) = search {
            params.push(("search", query));
        }
        let reply: HistoryReply = self.get(&params, timeout).await?;
        Ok(reply.history)
    }

    /// `mode=addfile` multipart POST. `cat`, not `category`, on add (the
    /// Lidarr quirk); the file field is `name` =
    /// (`{job_name}.nzb`, bytes, `application/x-nzb`). Never retried: a
    /// retried add could double-add the job and re-create the `.1` orphan.
    pub async fn add_file(
        &self,
        job_name: &str,
        nzb_bytes: &[u8],
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
        timeout: Duration,
    ) -> Result<AddResponse, SabnzbdError> {
        let priority_text;
        let pp_text;
        let mut params: Vec<(&str, &str)> = vec![("mode", "addfile"), ("nzbname", job_name)];
        if let Some(cat) = category {
            params.push(("cat", cat));
        }
        if let Some(value) = priority {
            priority_text = value.to_string();
            params.push(("priority", &priority_text));
        }
        if let Some(value) = post_processing {
            pp_text = value.to_string();
            params.push(("pp", &pp_text));
        }
        let (body, content_type) = multipart_nzb(job_name, nzb_bytes)
            .await
            .map_err(|err| ClientError::transport(Service::Sabnzbd, transport_error(err)))?;
        let url = self.api_url()?;
        let query = self.suffixed(&params);
        let response = self
            .http
            .post(url)
            .query(&query)
            .header(CONTENT_TYPE, content_type)
            .body(body)
            .timeout(timeout)
            .send()
            .await
            .map_err(|err| ClientError::transport(Service::Sabnzbd, transport_error(err)))?;
        self.parse_add(response).await
    }

    /// `mode=addurl` GET: hand SABnzbd the Newznab enclosure URL and let it
    /// fetch the NZB itself. Enqueue fallback only, for indexers reachable
    /// solely from the SABnzbd host; like `add_file` it mutates the queue
    /// and is never retried. Errors are scrubbed of echoed enclosure
    /// credentials before they surface.
    pub async fn add_url(
        &self,
        job_name: &str,
        nzb_url: &str,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
        timeout: Duration,
    ) -> Result<AddResponse, SabnzbdError> {
        let priority_text;
        let pp_text;
        let mut params: Vec<(&str, &str)> =
            vec![("mode", "addurl"), ("name", nzb_url), ("nzbname", job_name)];
        if let Some(cat) = category {
            params.push(("cat", cat));
        }
        if let Some(value) = priority {
            priority_text = value.to_string();
            params.push(("priority", &priority_text));
        }
        if let Some(value) = post_processing {
            pp_text = value.to_string();
            params.push(("pp", &pp_text));
        }
        let url = self.api_url()?;
        let query = self.suffixed(&params);
        let response = self
            .http
            .get(url)
            .query(&query)
            .timeout(timeout)
            .send()
            .await
            .map_err(|err| ClientError::transport(Service::Sabnzbd, transport_error(err)))?;
        match self.parse_add(response).await {
            Ok(added) => Ok(added),
            Err(err) => Err(redacted_addurl_error(&err)),
        }
    }

    /// Delete one queue job (`del_files` removes its incomplete bytes).
    pub async fn delete_queue(
        &self,
        nzo_id: &str,
        del_files: bool,
        timeout: Duration,
    ) -> Result<bool, SabnzbdError> {
        let flag = if del_files { "1" } else { "0" };
        let reply: StatusReply = self
            .get(
                &[
                    ("mode", "queue"),
                    ("name", "delete"),
                    ("value", nzo_id),
                    ("del_files", flag),
                ],
                timeout,
            )
            .await?;
        Ok(reply.ok())
    }

    /// Delete one history row. SABnzbd 5.0.4 applies `del_files` to a
    /// failed job's incomplete path only; completed output must use `0`.
    pub async fn delete_history(
        &self,
        nzo_id: &str,
        del_files: bool,
        archive: bool,
        timeout: Duration,
    ) -> Result<bool, SabnzbdError> {
        let files_flag = if del_files { "1" } else { "0" };
        let archive_flag = if archive { "1" } else { "0" };
        let reply: StatusReply = self
            .get(
                &[
                    ("mode", "history"),
                    ("name", "delete"),
                    ("value", nzo_id),
                    ("del_files", files_flag),
                    ("archive", archive_flag),
                ],
                timeout,
            )
            .await?;
        Ok(reply.ok())
    }

    /// GET the release's NZB URL (the enclosure, apikey already embedded)
    /// through the client that follows no redirect, and validate the
    /// bytes are a real NZB, not an indexer error page. Redirects are
    /// followed here under the hop rules an indexer's grab follows; one
    /// they refuse ends the fetch, logged, as a definitive answer.
    pub async fn fetch_nzb(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, NzbFetchError> {
        fetch_nzb(
            &self.nzb_http,
            &self.public_http,
            url,
            timeout,
            self.max_attempts,
            self.retry_backoff,
        )
        .await
    }

    fn api_url(&self) -> Result<reqwest::Url, SabnzbdError> {
        join_url(&self.base_url, &["api"]).ok_or_else(|| {
            ClientError::transport(Service::Sabnzbd, "the SABnzbd URL is not a usable address")
                .into()
        })
    }

    /// Params with `output=json` + `apikey` forced to the end (Lidarr
    /// `SabnzbdProxy.BuildRequest`).
    fn suffixed(&self, params: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        out.push(("output".to_owned(), "json".to_owned()));
        out.push(("apikey".to_owned(), self.api_key.clone()));
        out
    }

    async fn get<T>(&self, params: &[(&str, &str)], timeout: Duration) -> Result<T, SabnzbdError>
    where
        T: serde::de::DeserializeOwned,
    {
        let url = self.api_url()?;
        let query = self.suffixed(params);
        let query_refs: Vec<(&str, &str)> = query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let response = self
            .get_with_retry(&self.http, url.as_str(), &query_refs, timeout)
            .await
            .map_err(|err| ClientError::transport(Service::Sabnzbd, transport_error(err)))?;
        let data = self.parse_json(response).await?;
        serde_json::from_value(data).map_err(|err| non_json(decode_failure(&err)))
    }

    async fn get_with_retry(
        &self,
        http: &Client,
        url: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<reqwest::Response, reqwest::Error> {
        retrying(
            || http.get(url).query(query).timeout(timeout).send(),
            self.max_attempts,
            self.retry_backoff,
            |_| true,
        )
        .await
    }

    async fn parse_json(
        &self,
        response: reqwest::Response,
    ) -> Result<serde_json::Value, SabnzbdError> {
        let status = response.status().as_u16();
        if status == 403 {
            let wait = retry_after(response.headers());
            let snippet = response_snippet(response).await;
            if snippet.contains(HOSTNAME_REFUSED) {
                return Err(SabnzbdError::HostNotWhitelisted);
            }
            return Err(ClientError::for_status(
                Service::Sabnzbd,
                status,
                wait,
                snippet.as_bytes(),
            )
            .into());
        }
        let bytes = check_and_read(
            response,
            Service::Sabnzbd,
            MAX_SABNZBD_BODY_BYTES,
            || "the answer is too large to read".to_owned(),
            None,
            true,
        )
        .await?;
        parse_body(&String::from_utf8_lossy(&bytes))
    }

    async fn parse_add(&self, response: reqwest::Response) -> Result<AddResponse, SabnzbdError> {
        let data = self.parse_json(response).await?;
        serde_json::from_value(data).map_err(|err| non_json(decode_failure(&err)))
    }
}

/// GET a release's NZB straight from its link (the enclosure, its key
/// already embedded), following no redirect itself and checking every hop
/// by the web hop rules (`check_web_url`, `web_hop`): http or https, no
/// credentials, never https down to http, and never a private address once
/// an answer has come from the public internet. A refused link or hop ends
/// the fetch as a policy refusal, which is never handed to SABnzbd. The
/// bytes must be a real NZB, not an indexer's error page.
pub(super) async fn fetch_nzb(
    http: &Client,
    public_http: &Client,
    url: &str,
    timeout: Duration,
    max_attempts: u32,
    backoff: Duration,
) -> Result<Vec<u8>, NzbFetchError> {
    let mut link = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| check_web_url(&url))
        .ok_or(NzbFetchError::Refused(
            "the NZB link is not a plain web address",
        ))?;
    let mut hops = 0;
    let mut public_only = false;
    let response = loop {
        if url_is_always_blocked_literal(&link) {
            return Err(NzbFetchError::Refused("the NZB link is never allowed"));
        }
        if public_only && url_is_non_public_literal(&link) {
            return Err(NzbFetchError::Refused(
                "a public NZB link led to a private address",
            ));
        }
        let client = if public_only { public_http } else { http };
        let response = retrying(
            || client.get(link.as_str()).timeout(timeout).send(),
            max_attempts,
            backoff,
            |err| !is_public_lookup_error(err),
        )
        .await
        .map_err(|err| {
            if public_only && is_public_lookup_error(&err) {
                NzbFetchError::Refused("the name has no public address")
            } else {
                NzbFetchError::Transport(transport_error(err))
            }
        })?;
        let remote_ip = response.remote_addr().map(|address| address.ip());
        if public_only && !remote_ip.is_some_and(is_public_ip) {
            return Err(NzbFetchError::Refused(
                "a public NZB link led to a private address",
            ));
        }
        if remote_ip.is_some_and(is_public_ip) {
            public_only = true;
        }
        let status = response.status();
        if !status.is_redirection() {
            break response;
        }
        let next = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|location| location.to_str().ok())
            .and_then(|location| link.join(location).ok())
            .filter(|_| hops < MAX_GRAB_HOPS)
            .and_then(|next| web_hop(&link, &next));
        let Some(next) = next else {
            // The link carries a key, so neither address is logged.
            tracing::warn!(
                status = status.as_u16(),
                hops,
                "an NZB link redirected where a grab does not go; not followed"
            );
            return Err(NzbFetchError::Refused("a redirect a grab does not follow"));
        };
        link = next;
        hops += 1;
    };
    let status = response.status().as_u16();
    if status >= 400 {
        let bytes = read_capped(response, 8 * 1024).await.unwrap_or_default();
        if release_gone_status(status, &bytes) {
            return Err(NzbFetchError::Gone);
        }
        return Err(NzbFetchError::Definitive {
            status,
            snippet: snippet_of(&bytes),
        });
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = read_capped(response, MAX_NZB_BYTES)
        .await
        .map_err(|error| match error {
            BodyError::TooLarge => NzbFetchError::TooLarge,
            BodyError::Transport(detail) => NzbFetchError::Transport(detail),
        })?;
    checked_nzb(bytes, status, content_type)
}

/// A SABnzbd answer that is not the documented JSON.
fn non_json(detail: String) -> SabnzbdError {
    ClientError::decode(Service::Sabnzbd, detail).into()
}

/// A SABnzbd API-level error: a refused key, or SABnzbd's own message.
fn api_error(message: String) -> SabnzbdError {
    if is_auth_error(&message) {
        return ClientError::Auth {
            service: Service::Sabnzbd,
            status: None,
            detail: message,
        }
        .into();
    }
    SabnzbdError::Api(message)
}

/// Rebuild an addurl failure with echoed enclosure credentials
/// scrubbed. SABnzbd's own answer is what can echo
/// them; a transport failure never holds the URL to begin with.
fn redacted_addurl_error(err: &SabnzbdError) -> SabnzbdError {
    let redacted = |detail: &String| redact_query_secrets(detail);
    match err {
        SabnzbdError::Api(message) => SabnzbdError::Api(redacted(message)),
        SabnzbdError::Client(ClientError::Auth {
            service,
            status,
            detail,
        }) => ClientError::Auth {
            service: *service,
            status: *status,
            detail: redacted(detail),
        }
        .into(),
        SabnzbdError::Client(ClientError::BadRequest { service, detail }) => {
            ClientError::BadRequest {
                service: *service,
                detail: redacted(detail),
            }
            .into()
        }
        SabnzbdError::Client(ClientError::Decode { service, detail }) => ClientError::Decode {
            service: *service,
            detail: redacted(detail),
        }
        .into(),
        other => other.clone(),
    }
}

/// Both SABnzbd error forms: plain-text `error: …` and JSON
/// `{"status": false, "error": …}`.
fn parse_body(text: &str) -> Result<serde_json::Value, SabnzbdError> {
    let trimmed = text.trim();
    if trimmed.to_ascii_lowercase().starts_with("error") {
        let message = trimmed
            .split_once(':')
            .map(|(_, rest)| rest.trim())
            .unwrap_or(trimmed)
            .to_owned();
        return Err(api_error(message));
    }
    let data: serde_json::Value =
        serde_json::from_str(text).map_err(|err| non_json(decode_failure(&err)))?;
    if let Some(error_text) = data.get("error").and_then(serde_json::Value::as_str)
        && is_false(data.get("status"))
    {
        return Err(api_error(error_text.to_owned()));
    }
    Ok(data)
}

/// SABnzbd serialises the status boolean as `false` or `"False"`,
/// matched case-insensitively.
fn is_false(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(flag)) => !flag,
        Some(serde_json::Value::String(text)) => text.trim().eq_ignore_ascii_case("false"),
        _ => false,
    }
}

fn is_auth_error(message: &str) -> bool {
    let low = message.to_ascii_lowercase();
    low.contains("api key incorrect") || low.contains("api key required")
}

/// The start of an error body, credentials scrubbed. One longer than a
/// few kilobytes reads as empty.
pub(super) async fn response_snippet(response: reqwest::Response) -> String {
    let bytes = read_capped(response, 8 * 1024).await.unwrap_or_default();
    snippet_of(&bytes)
}

/// The first 200 characters of a body, scrubbed whole before the cut.
pub(super) fn snippet_of(bytes: &[u8]) -> String {
    redact_query_secrets(&String::from_utf8_lossy(bytes))
        .chars()
        .take(200)
        .collect()
}

/// How much of a body the NZB head check reads.
const NZB_HEAD_BYTES: usize = 16 * 1024;

/// Whether an answer to an NZB fetch says the release is gone: HTTP 404 or
/// 410 (unless the body is an `<error>` with another code, which speaks
/// about the request), or another 4xx that carries `<error code="300">`. A
/// refused key (401, 403) and a rate limit (429) never are.
fn release_gone_status(status: u16, body: &[u8]) -> bool {
    match status {
        404 | 410 => !other_error_answer(body),
        401 | 403 | 429 => false,
        400..=499 => release_gone(body),
        _ => false,
    }
}

/// The NZB head check, on the first [`NZB_HEAD_BYTES`] of a body: an NZB
/// is a document whose root element is `nzb` (any prefix, any case), after
/// its declaration, comments and doctype. A document with another root,
/// such as an indexer's `<error>`, is not one, whatever it starts with.
/// When the head ends before a root element shows (a prologue spanning
/// [`NZB_HEAD_BYTES`], or text ahead of the document), the earlier test
/// decides: `<?xml` up front when truncated at [`NZB_HEAD_BYTES`], or `<nzb`
/// anywhere in the head.
fn looks_like_nzb(head: &[u8]) -> bool {
    if let Some(root) = root_element(head) {
        return root.eq_ignore_ascii_case(b"nzb");
    }
    let lower = head
        .strip_prefix(b"\xEF\xBB\xBF".as_slice())
        .unwrap_or(head)
        .trim_ascii_start()
        .to_ascii_lowercase();
    (head.len() == NZB_HEAD_BYTES && lower.starts_with(b"<?xml"))
        || lower.starts_with(b"<nzb")
        || lower.windows(4).any(|w| w == b"<nzb")
}

/// The local name of the first element in `head`, after a byte-order mark,
/// white space, processing instructions (the XML declaration), comments and
/// a doctype with its internal subset. `None` when the head ends first or
/// is not an XML document.
fn root_element(head: &[u8]) -> Option<&[u8]> {
    let mut rest = head
        .strip_prefix(b"\xEF\xBB\xBF".as_slice())
        .unwrap_or(head);
    loop {
        rest = rest.trim_ascii_start();
        rest = rest.strip_prefix(b"<")?;
        if let Some(after) = rest.strip_prefix(b"?") {
            rest = after.split_at(find(after, b"?>")? + 2).1;
        } else if let Some(after) = rest.strip_prefix(b"!--") {
            rest = after.split_at(find(after, b"-->")? + 3).1;
        } else if let Some(after) = rest.strip_prefix(b"!") {
            rest = after.split_at(declaration_end(after)? + 1).1;
        } else {
            let name_end = rest
                .iter()
                .position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/'))?;
            let name = &rest[..name_end];
            return Some(name.rsplit(|byte| *byte == b':').next().unwrap_or(name));
        }
    }
}

/// Where `needle` starts in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The `>` that ends a `<!DOCTYPE ...>` declaration, past quoted text and
/// an internal subset in brackets.
fn declaration_end(text: &[u8]) -> Option<usize> {
    let (mut quote, mut depth) = (None, 0_usize);
    for (at, byte) in text.iter().enumerate() {
        match (quote, byte) {
            (Some(open), close) if open == *close => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(*byte),
            (None, b'[') => depth += 1,
            (None, b']') => depth = depth.saturating_sub(1),
            (None, b'>') if depth == 0 => return Some(at),
            (None, _) => {}
        }
    }
    None
}

/// The one file field SABnzbd reads: field `name`, filename
/// `{job_name}.nzb`, type `application/x-nzb`. The filename goes as written,
/// not percent-encoded, as it always has. Answers the finished body and its
/// content type: a body in memory can be sent again after a 307 or 308, and a
/// form's stream cannot.
async fn multipart_nzb(
    job_name: &str,
    nzb_bytes: &[u8],
) -> Result<(Vec<u8>, String), reqwest::Error> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/x-nzb"));
    let part = Part::bytes(nzb_bytes.to_vec())
        .file_name(format!("{job_name}.nzb"))
        .headers(headers);
    let form = Form::new().percent_encode_noop().part("name", part);
    let content_type = format!("multipart/form-data; boundary={}", form.boundary());
    let chunks: Vec<_> = form.into_stream().try_collect().await?;
    Ok((chunks.concat(), content_type))
}

// ---------------------------------------------------------------------------
// Queue layer.
// ---------------------------------------------------------------------------

/// Queue states that move 0 bytes (never active transfers). Anything else
/// in the queue that isn't true `Downloading` is post-processing.
const QUEUE_NOT_ACTIVE: [&str; 4] = ["queued", "grabbing", "propagating", "paused"];
/// History window for job lookups.
const HISTORY_LIMIT: u32 = 50;
/// Failure-path-only bound for the suffix walk.
const REMAP_WALK_BUDGET: usize = 10_000;
/// Bound for the mount-has-files probe.
const MOUNT_PROBE_BUDGET: usize = 5_000;
/// History sample for mount diagnosis.
const DIAGNOSIS_SAMPLE: usize = 3;

/// Client-agnostic task correlation, Usenet half.
#[derive(Debug, Clone, Default)]
pub struct TaskHandle {
    /// Always `usenet` here.
    pub source: String,
    /// `droppedneedle-{task_id}`: the pre-enqueue key.
    pub job_name: String,
    /// SABnzbd's unique key, filled after the add returns.
    pub nzo_id: String,
}

/// One status poll.
#[derive(Debug, Clone, Default)]
pub struct TaskStatus {
    /// `queued` / `downloading` / `processing` / `completed` / `failed`.
    pub status: String,
    /// Usenet jobs are folder-granular: always 1 file.
    pub files_total: u32,
    /// 1 once completed.
    pub files_completed: u32,
    /// Total bytes (queue: from MB; history: `bytes`).
    pub bytes_total: u64,
    /// Bytes in hand.
    pub bytes_downloaded: u64,
    /// 0-100; held at 100 through post-processing.
    pub progress_percent: f64,
    /// Failure detail when `failed`.
    pub error: Option<String>,
    /// True only for the true `Downloading` state.
    pub has_active_transfer: bool,
    /// 1 when the job was found, 0 when it is (not yet) anywhere.
    pub matched_transfers: u32,
}

/// Fresh evidence about bytes and client records.
#[derive(Debug, Clone, Default)]
pub struct Materialization {
    /// `active` / `completed` / `failed` / `missing`.
    pub state: String,
    /// Resolved job id, when known.
    pub nzo_id: String,
    /// SABnzbd-namespace storage path, when reported.
    pub remote_storage: String,
    /// DroppedNeedle mount root.
    pub mount_root: String,
    /// Exact local workspace, when resolvable.
    pub workspace_path: String,
    /// Whether the mount itself is usable.
    pub mount_healthy: bool,
}

/// Mount cross-check.
#[derive(Debug, Clone)]
pub struct MountDiagnosis {
    /// SABnzbd can introspect its downloads: always true here.
    pub supported: bool,
    /// Completed rows seen.
    pub completed_downloads: usize,
    /// Whether the mount holds any file at all.
    pub mount_has_files: bool,
    /// Whether the mount root exists and this container can read it.
    pub mount_readable: bool,
    /// Sampled completions locatable under the mount.
    pub resolvable_downloads: usize,
    /// Sampled completions whose job folder is still under the mount.
    pub sampled_downloads: usize,
    /// SABnzbd's own complete dir, in its namespace.
    pub client_downloads_dir: Option<String>,
}

/// Health answer.
#[derive(Debug, Clone)]
pub struct Health {
    /// `ok` or `error`.
    pub status: String,
    /// Server version, when known.
    pub version: Option<String>,
    /// Human summary.
    pub message: String,
}

/// Redirects a direct NZB fetch follows at most, as an indexer's grab does.
const MAX_GRAB_HOPS: usize = 5;

/// The bytes, when they are a real NZB and not an indexer's error page.
fn checked_nzb(
    bytes: Vec<u8>,
    status: u16,
    content_type: Option<String>,
) -> Result<Vec<u8>, NzbFetchError> {
    if looks_like_nzb(&bytes[..bytes.len().min(NZB_HEAD_BYTES)]) {
        return Ok(bytes);
    }
    if release_gone(&bytes) {
        return Err(NzbFetchError::Gone);
    }
    Err(NzbFetchError::ContentRejection {
        status,
        content_type,
        snippet: snippet_of(&bytes),
    })
}

/// Fetch a release's NZB through its indexer's client, so the grab is paced
/// and counted on the indexer. The download worker asks, so it is background.
pub(super) async fn grab_nzb(grab: &NewznabClient, url: &str) -> Result<Vec<u8>, NzbFetchError> {
    let bytes = grab
        .fetch_nzb(url, RequestPriority::BackgroundSync)
        .await
        .map_err(|error| grab_failed(&error))?;
    checked_nzb(bytes, 200, None)
}

/// A failed grab in the terms the enqueue path decides on. The error names
/// only the provider, never the enclosure URL or its key.
fn grab_failed(error: &ProviderError) -> NzbFetchError {
    let status = match error {
        ProviderError::RateLimited { .. } => {
            return NzbFetchError::Paced {
                retry_after: error.retry_after_secs(),
            };
        }
        ProviderError::Payload {
            kind: PayloadKind::TooLarge,
            ..
        } => return NzbFetchError::TooLarge,
        ProviderError::Transport { .. } => {
            return NzbFetchError::Transport(error.to_string());
        }
        ProviderError::Invalid { .. } | ProviderError::Redirect { .. } => {
            return NzbFetchError::Refused("the indexer refused the NZB address");
        }
        ProviderError::NotFound { .. } => return NzbFetchError::Gone,
        ProviderError::Unauthorized { .. } | ProviderError::Rejected { .. } => 401,
        ProviderError::Forbidden { .. } => 403,
        ProviderError::Unavailable { .. } => 503,
        ProviderError::BadRequest { status, .. } | ProviderError::Server { status, .. } => *status,
        _ => 502,
    };
    NzbFetchError::Definitive {
        status,
        snippet: String::new(),
    }
}

/// The download side of Usenet: enqueue, poll, abort, locate.
///
/// Enqueue fetches the NZB, validates it, and `addfile`s it; only a
/// no-response transport failure falls back to `addurl`, never a policy
/// refusal of the address or a hop. A release from a
/// native Newznab indexer is fetched through that indexer's client; one
/// from Prowlarr (a service the user runs) or a plugin is fetched directly.
/// Status walks
/// queue→history, and only the true `Downloading` state sets
/// `has_active_transfer`, so Grabbing/Queued/Paused/post-processing never
/// trip the stall/queued watchdogs.
pub struct SabnzbdQueue {
    client: SabnzbdClient,
    // The key itself lives only in the raw client; the queue keeps just
    // the configured bit for `is_configured`.
    configured: bool,
    mount: PathBuf,
    policy: UsenetPolicy,
    complete_dir_cache: Mutex<Option<String>>,
}

impl SabnzbdQueue {
    /// Build over the raw client. `downloads_mount` is DroppedNeedle's
    /// mount of SABnzbd's completed output.
    pub fn new(
        client: SabnzbdClient,
        url: &str,
        api_key: &str,
        downloads_mount: PathBuf,
        policy: UsenetPolicy,
    ) -> Self {
        SabnzbdQueue {
            client,
            configured: !url.is_empty() && !api_key.is_empty(),
            // A relative folder means "under the working directory"; made
            // absolute once so every path joined onto it is too.
            mount: std::path::absolute(&downloads_mount).unwrap_or(downloads_mount),
            policy,
            complete_dir_cache: Mutex::new(None),
        }
    }

    /// Client name for routing.
    pub fn client_name(&self) -> &'static str {
        "sabnzbd"
    }

    /// Configured means URL + key were both present at build time.
    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// DroppedNeedle's mount of SABnzbd's completed output.
    pub fn downloads_mount(&self) -> &Path {
        &self.mount
    }

    /// Health never raises: failures become the error variant.
    pub async fn health_check(&self) -> Health {
        match self.client.version(self.policy.poll_timeout).await {
            Ok(version) => Health {
                status: "ok".to_owned(),
                version: if version.is_empty() {
                    None
                } else {
                    Some(version.clone())
                },
                message: if version.is_empty() {
                    "SABnzbd".to_owned()
                } else {
                    format!("SABnzbd {version}")
                },
            },
            Err(SabnzbdError::Client(error @ ClientError::Redirected { .. })) => Health {
                status: "error".to_owned(),
                version: None,
                message: error.to_string(),
            },
            Err(error @ SabnzbdError::HostNotWhitelisted) => Health {
                status: "error".to_owned(),
                version: None,
                message: error.to_string(),
            },
            Err(err) => {
                // Health surfaces a plain summary; the technical detail
                // stays in the log, never on the status surface.
                tracing::warn!(%err, "sabnzbd health check failed");
                Health {
                    status: "error".to_owned(),
                    version: None,
                    message: if err.is_auth() {
                        "SABnzbd rejected the API key".to_owned()
                    } else {
                        "SABnzbd unreachable".to_owned()
                    },
                }
            }
        }
    }

    /// SABnzbd's category names (for the settings picker).
    pub async fn get_categories(&self) -> Result<Vec<String>, SabnzbdError> {
        self.client.get_cats(self.policy.poll_timeout).await
    }

    /// SABnzbd's completed-downloads dir (the settings mount hint).
    pub async fn get_complete_dir(&self) -> Result<String, SabnzbdError> {
        Ok(self.complete_dir().await)
    }

    /// Enqueue one album release: `droppedneedle-{task_id}` job, NZB
    /// fetched as `grab` says + validated, `addfile`'d.
    /// `category`/`priority`/`pp` ride along.
    pub async fn enqueue_album(
        &self,
        task_id: &str,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        self.enqueue(
            task_id,
            None,
            nzb_url,
            grab,
            category,
            priority,
            post_processing,
        )
        .await
    }

    /// Enqueue one album release under a worker-built job name. The worker
    /// passes `droppedneedle-{task_id}-{candidate_index}`:
    /// the counter keeps failover attempts distinct on the client and is
    /// the shape the orphan reconciler recognises. `grab` says how the
    /// release's NZB is fetched.
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_album_as(
        &self,
        task_id: &str,
        job_name: &str,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        self.enqueue(
            task_id,
            Some(job_name),
            nzb_url,
            grab,
            category,
            priority,
            post_processing,
        )
        .await
    }

    /// Enqueue one track. Usenet has no reliable single-track search: the
    /// track resolved to its album upstream, so this is the same
    /// release enqueue under a track-derived job name.
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_track(
        &self,
        task_id: &str,
        track_job: &str,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        self.enqueue(
            task_id,
            Some(track_job),
            nzb_url,
            grab,
            category,
            priority,
            post_processing,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn enqueue(
        &self,
        task_id: &str,
        job_name: Option<&str>,
        nzb_url: Option<&str>,
        grab: NzbGrab<'_>,
        category: Option<&str>,
        priority: Option<i32>,
        post_processing: Option<i32>,
    ) -> Result<TaskHandle, SabnzbdError> {
        let Some(url) = nzb_url else {
            return Err(SabnzbdError::MissingNzbUrl);
        };
        let job_name = job_name.unwrap_or("").to_owned();
        let job_name = if job_name.is_empty() {
            format!("droppedneedle-{task_id}")
        } else {
            job_name
        };
        let fetched = match grab {
            NzbGrab::Indexer(grab) => grab_nzb(grab, url).await,
            NzbGrab::Direct => {
                self.client
                    .fetch_nzb(url, self.policy.enqueue_timeout)
                    .await
            }
        };
        let nzb_bytes = match fetched {
            Ok(bytes) => bytes,
            Err(NzbFetchError::Transport(_)) => {
                // No-response transport failure: this indexer may be
                // reachable only from the SABnzbd host, so hand SABnzbd
                // the enclosure URL. The URL is never logged: enclosures
                // carry the indexer apikey. A grab through the indexer's
                // client already counted this one against its cap.
                let response = self
                    .client
                    .add_url(
                        &job_name,
                        url,
                        category,
                        priority,
                        post_processing,
                        self.policy.enqueue_timeout,
                    )
                    .await?;
                let Some(nzo_id) = response.nzo_ids.first() else {
                    return Err(SabnzbdError::RejectedNzbUrl);
                };
                return Ok(TaskHandle {
                    source: crate::downloads::source_tag::SourceTag::Usenet.to_string(),
                    job_name,
                    nzo_id: nzo_id.clone(),
                });
            }
            Err(NzbFetchError::Refused(_)) => return Err(SabnzbdError::RejectedNzb),
            Err(NzbFetchError::Definitive { status, .. }) => {
                return Err(SabnzbdError::NzbRefused { status });
            }
            Err(NzbFetchError::Gone) => return Err(SabnzbdError::NzbGone),
            Err(NzbFetchError::Paced { retry_after }) => {
                return Err(SabnzbdError::NzbPaced { retry_after });
            }
            Err(NzbFetchError::TooLarge) => return Err(SabnzbdError::NzbTooLarge),
            Err(NzbFetchError::ContentRejection { snippet, .. }) => {
                // An error page can echo the URL it was asked for.
                return Err(SabnzbdError::Api(format!(
                    "indexer returned a non-NZB body (likely an error/limit page): {snippet}"
                )));
            }
        };
        let response = self
            .client
            .add_file(
                &job_name,
                &nzb_bytes,
                category,
                priority,
                post_processing,
                self.policy.enqueue_timeout,
            )
            .await?;
        let Some(nzo_id) = response.nzo_ids.first() else {
            return Err(SabnzbdError::RejectedNzb);
        };
        Ok(TaskHandle {
            source: crate::downloads::source_tag::SourceTag::Usenet.to_string(),
            job_name,
            nzo_id: nzo_id.clone(),
        })
    }

    /// Poll queue, then history. A job in neither reads `missing` with no
    /// matched transfers: just added and not listed yet, or gone. Callers
    /// tell the two apart by time (the materialize watchdog) and never
    /// treat a missing job as live.
    pub async fn get_status(&self, handle: &TaskHandle) -> Result<TaskStatus, SabnzbdError> {
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        if let Some(slot) = unique_queue_slot(&queue.slots, handle)? {
            return Ok(queue_status(slot));
        }
        if let Some(slot) = self.find_history_slot(handle).await? {
            return Ok(history_status(&slot));
        }
        Ok(TaskStatus {
            status: "missing".to_owned(),
            ..TaskStatus::default()
        })
    }

    /// Stop an active job and remove only client-owned incomplete data.
    /// Completed output is not client-owned: abort returns false so the
    /// cleanup service validates and removes its exact workspace first.
    pub async fn abort(&self, handle: &TaskHandle) -> Result<bool, SabnzbdError> {
        let nzo_id = self.resolve_nzo_id(handle).await?;
        if nzo_id.is_empty() {
            return Ok(true);
        }
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        if queue.slots.iter().any(|slot| slot.nzo_id == nzo_id) {
            return self
                .client
                .delete_queue(&nzo_id, true, self.policy.poll_timeout)
                .await;
        }
        let slot = self.find_history_slot(handle).await?;
        let Some(slot) = slot else {
            return Ok(true);
        };
        if slot.status.eq_ignore_ascii_case("failed") {
            return self
                .client
                .delete_history(&nzo_id, true, false, self.policy.poll_timeout)
                .await;
        }
        Ok(false)
    }

    /// Fresh evidence about the job's bytes and records, inspected
    /// separately from removal so local cleanup stays durable.
    pub async fn inspect_materialization(
        &self,
        handle: &TaskHandle,
    ) -> Result<Materialization, SabnzbdError> {
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        if let Some(slot) = unique_queue_slot(&queue.slots, handle)? {
            return Ok(Materialization {
                state: "active".to_owned(),
                nzo_id: slot.nzo_id.clone(),
                mount_root: self.mount.display().to_string(),
                mount_healthy: self.downloads_mount_healthy().await,
                ..Materialization::default()
            });
        }
        let slot = self.find_history_slot(handle).await?;
        let mount_healthy = self.downloads_mount_healthy().await;
        let Some(slot) = slot else {
            return Ok(Materialization {
                state: "missing".to_owned(),
                mount_root: self.mount.display().to_string(),
                mount_healthy,
                ..Materialization::default()
            });
        };
        let local = if slot.storage.is_empty() {
            None
        } else {
            self.exact_local_storage(&slot.storage, &slot.category)
                .await?
        };
        Ok(Materialization {
            state: if slot.status.eq_ignore_ascii_case("failed") {
                "failed".to_owned()
            } else {
                "completed".to_owned()
            },
            nzo_id: slot.nzo_id.clone(),
            remote_storage: slot.storage.clone(),
            mount_root: self.mount.display().to_string(),
            workspace_path: local
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            mount_healthy,
        })
    }

    /// Drop history records after local cleanup is durable. Completed
    /// output was removed locally and must use `del_files=false`; only a
    /// failed job's incomplete bytes go with the record.
    pub async fn discard_client_artifacts(
        &self,
        handle: &TaskHandle,
    ) -> Result<bool, SabnzbdError> {
        let slot = self.find_history_slot(handle).await?;
        let Some(slot) = slot else {
            let queue = self.client.queue(self.policy.poll_timeout).await?;
            let still_queued = queue
                .slots
                .iter()
                .any(|item| slot_matches(&item.nzo_id, &item.filename, handle));
            return Ok(!still_queued);
        };
        self.client
            .delete_history(
                &slot.nzo_id,
                slot.status.eq_ignore_ascii_case("failed"),
                false,
                self.policy.poll_timeout,
            )
            .await
    }

    /// Cross-check completions against the mount so a silently-wrong path
    /// is caught proactively. Never raises.
    pub async fn diagnose_downloads_mount(&self) -> MountDiagnosis {
        let client_dir = self.complete_dir().await;
        let slots = self
            .client
            .history(20, None, None, self.policy.poll_timeout)
            .await
            .map(|history| history.slots)
            .unwrap_or_default();
        let completed: Vec<&str> = slots
            .iter()
            .filter(|slot| {
                slot.status.eq_ignore_ascii_case("completed") && !slot.storage.is_empty()
            })
            .map(|slot| slot.storage.as_str())
            .collect();
        diagnose_mount(&self.mount, client_dir, &completed, "sabnzbd").await
    }

    async fn find_history_slot(
        &self,
        handle: &TaskHandle,
    ) -> Result<Option<HistorySlot>, SabnzbdError> {
        // Query by nzo_id alone when we have it: also passing
        // search=job_name risks a logical AND that drops the row when SAB renamed
        // the job (category sorting, `.1` dedup), making a completed job
        // read as never-completed and falsely blocklisting a good release.
        // job_name search is only the pre-enqueue crash-recovery fallback.
        let nzo_ids = non_empty(handle.nzo_id.clone());
        let search = if nzo_ids.is_some() {
            None
        } else {
            non_empty(handle.job_name.clone())
        };
        let history = self
            .client
            .history(
                HISTORY_LIMIT,
                search.as_deref(),
                nzo_ids.as_deref(),
                self.policy.poll_timeout,
            )
            .await?;
        let mut matches = history
            .slots
            .into_iter()
            .filter(|slot| slot_matches(&slot.nzo_id, &slot.name, handle));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(SabnzbdError::AmbiguousIdentity);
        }
        Ok(first)
    }

    async fn resolve_nzo_id(&self, handle: &TaskHandle) -> Result<String, SabnzbdError> {
        if !handle.nzo_id.is_empty() {
            return Ok(handle.nzo_id.clone());
        }
        if let Some(slot) = self.find_history_slot(handle).await? {
            return Ok(slot.nzo_id);
        }
        let queue = self.client.queue(self.policy.poll_timeout).await?;
        Ok(unique_queue_slot(&queue.slots, handle)?
            .map(|slot| slot.nzo_id.clone())
            .unwrap_or_default())
    }

    /// Whether the downloads mount itself is usable. False only when the
    /// mount root is missing or unreadable (a real environment fault). A
    /// healthy mount whose per-job folder is merely empty is a release
    /// problem, not a mount fault.
    async fn downloads_mount_healthy(&self) -> bool {
        mount_healthy(&self.mount).await
    }

    /// Cached `complete_dir`, but only non-empty values: a transient
    /// failure must not poison the cache and force the basename-only
    /// remap forever.
    async fn complete_dir(&self) -> String {
        if let Some(cached) = self.complete_dir_cache.lock().await.clone() {
            return cached;
        }
        let value = self
            .client
            .get_config(self.policy.poll_timeout)
            .await
            .map(|config| config.misc.complete_dir)
            .unwrap_or_default();
        if !value.is_empty() {
            *self.complete_dir_cache.lock().await = Some(value.clone());
        }
        value
    }

    /// Cleanup-evidence mapping only when SAB's complete root is known
    /// exactly. The complete folder itself is never one job's storage, so an
    /// empty remainder maps to nothing. A job outside the complete folder is
    /// mapped from the absolute folder of the category SABnzbd filed it under.
    async fn exact_local_storage(
        &self,
        storage: &str,
        category: &str,
    ) -> Result<Option<PathBuf>, SabnzbdError> {
        if let Some(cached) = self.complete_dir_cache.lock().await.clone()
            && let Some(local) = resolve_exact_local_storage(&self.mount, &cached, storage).await
        {
            return Ok(Some(local));
        }
        let config = self.client.get_config(self.policy.poll_timeout).await?;
        if !config.misc.complete_dir.is_empty() {
            *self.complete_dir_cache.lock().await = Some(config.misc.complete_dir.clone());
        }
        if let Some(local) =
            resolve_exact_local_storage(&self.mount, &config.misc.complete_dir, storage).await
        {
            return Ok(Some(local));
        }
        if let Some(dir) = category_dir(&config.categories, category)
            && let Some(local) = resolve_exact_local_storage(&self.mount, dir, storage).await
        {
            return Ok(Some(local));
        }
        tracing::warn!(
            storage,
            complete_dir = %config.misc.complete_dir,
            category,
            mount = %self.mount.display(),
            "SABnzbd storage path did not match complete_dir or category folder"
        );
        Ok(None)
    }
}

/// Whether the downloads mount itself is usable. False only when the mount
/// root is missing or unreadable (a real environment fault). A healthy mount
/// whose per-job folder is merely empty is a release problem, not a mount
/// fault.
pub(super) async fn mount_healthy(mount: &Path) -> bool {
    let mount = mount.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if !mount.is_dir() {
            return false;
        }
        // Force a readdir; raises when unreadable.
        std::fs::read_dir(&mount).is_ok()
    })
    .await
    .unwrap_or(false)
}

/// The mount cross-check shared by SABnzbd and NZBGet over the client's
/// completed job folders (`storage`, newest first). A sampled job folder
/// still under the mount proves the mount maps; one that is gone was most
/// likely moved after import, so it is not sampled. Whether the mount root
/// itself reads is checked even with no completions.
pub(super) async fn diagnose_mount(
    mount: &Path,
    client_dir: String,
    completed: &[&str],
    client: &'static str,
) -> MountDiagnosis {
    let mount_readable = mount_healthy(mount).await;
    let (mut sampled, mut resolvable) = (0, 0);
    for storage in completed.iter().take(DIAGNOSIS_SAMPLE) {
        let Some(local) = local_storage(mount, &client_dir, storage, client).await else {
            continue;
        };
        let probe = mount.to_path_buf();
        if let Some(found) = tokio::task::spawn_blocking(move || dir_has_file(&probe, &local))
            .await
            .unwrap_or(None)
        {
            sampled += 1;
            resolvable += usize::from(found);
        }
    }
    let mount_has_files = if completed.is_empty() {
        true
    } else {
        let probe = mount.to_path_buf();
        tokio::task::spawn_blocking(move || mount_has_any_file(&probe))
            .await
            .unwrap_or(false)
    };
    MountDiagnosis {
        supported: true,
        completed_downloads: completed.len(),
        mount_has_files,
        mount_readable,
        resolvable_downloads: resolvable,
        sampled_downloads: sampled,
        client_downloads_dir: non_empty(client_dir),
    }
}

/// Remap a client's job folder (its namespace) onto the DroppedNeedle mount
/// by stripping the client's `complete_dir` prefix, basename fallback when
/// the prefix doesn't match. Repairs two deterministic breakages first
/// (issue #245): backslash paths from a Windows-native client, and a mount
/// pointed at a category subfolder via a bounded suffix walk. A storage that
/// names no folder below `complete_dir` (the complete folder itself, or
/// nothing at all) maps to nothing: the whole downloads folder is never one
/// job's output.
pub(super) async fn local_storage(
    mount: &Path,
    complete_dir: &str,
    storage: &str,
    client: &'static str,
) -> Option<PathBuf> {
    let remote = posix_parts(storage);
    if !complete_dir.is_empty() {
        let complete = posix_parts(complete_dir);
        if let Some(relative) = strip_prefix(&remote, &complete) {
            if relative.is_empty() {
                return None;
            }
            let direct: PathBuf = mount.join(relative.join("/"));
            if tokio::fs::metadata(&direct)
                .await
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
            {
                return Some(direct);
            }
            let walk_mount = mount.to_path_buf();
            let owned: Vec<String> = relative.to_vec();
            let walked = tokio::task::spawn_blocking(move || suffix_walk(&walk_mount, &owned))
                .await
                .unwrap_or(None);
            if walked.is_some() {
                return walked;
            }
        }
        tracing::warn!(
            client,
            storage,
            complete_dir,
            mount = mount.display().to_string().as_str(),
            fallback = remote.last().unwrap_or(&String::new()).as_str(),
            "download client storage remap failed; falling back to basename"
        );
    }
    remote.last().map(|name| mount.join(name))
}

/// Cleanup-evidence mapping only when the client's complete root is known
/// exactly. The complete folder itself is never one job's storage, so an
/// empty remainder maps to nothing.
pub(super) fn exact_local_storage(
    mount: &Path,
    complete_dir: &str,
    storage: &str,
) -> Option<PathBuf> {
    if mount.as_os_str().is_empty()
        || complete_dir.is_empty()
        || has_parent_segment(complete_dir)
        || has_parent_segment(storage)
    {
        return None;
    }
    let complete = posix_parts(complete_dir);
    if complete.is_empty() {
        return None;
    }
    let remote = posix_parts(storage);
    let relative = strip_prefix(&remote, &complete).filter(|rest| !rest.is_empty())?;
    Some(mount.join(relative.join("/")))
}

/// Cleanup-evidence mapping when the client's complete root is known exactly,
/// falling back to a bounded suffix walk under `mount` when the direct join
/// is not an existing directory on disk (such as a mount pointed at a category
/// subfolder). Preserves `exact_local_storage`'s `..` traversal refusal and
/// returns the direct path if the folder is already absent from disk.
pub(super) async fn resolve_exact_local_storage(
    mount: &Path,
    complete_dir: &str,
    storage: &str,
) -> Option<PathBuf> {
    let direct = exact_local_storage(mount, complete_dir, storage)?;
    if tokio::fs::symlink_metadata(&direct)
        .await
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
    {
        return Some(direct);
    }
    let complete = posix_parts(complete_dir);
    let remote = posix_parts(storage);
    let relative = strip_prefix(&remote, &complete).filter(|rest| !rest.is_empty())?;
    let walk_mount = mount.to_path_buf();
    let owned: Vec<String> = relative.to_vec();
    let walked = tokio::task::spawn_blocking(move || suffix_walk(&walk_mount, &owned))
        .await
        .unwrap_or(None);
    Some(walked.unwrap_or(direct))
}

/// The absolute folder of one category, when SABnzbd keeps its jobs outside
/// the complete folder. Prefers an exact name match over ASCII case folding;
/// a relative folder lies below the complete folder, which `complete_dir`
/// already covers.
fn category_dir<'a>(categories: &'a [Category], category: &str) -> Option<&'a str> {
    if category.is_empty() {
        return None;
    }
    let row = categories
        .iter()
        .find(|row| row.name == category)
        .or_else(|| {
            categories
                .iter()
                .find(|row| row.name.eq_ignore_ascii_case(category))
        })?;
    is_absolute_dir(&row.dir).then_some(row.dir.as_str())
}

fn has_parent_segment(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| part == "..")
}

/// Whether a client-side folder is a safe absolute path, POSIX or Windows
/// (drive or UNC), with at least one real path component.
pub(super) fn is_absolute_dir(dir: &str) -> bool {
    // SABnzbd's trailing `*` unpacks files flat into the category folder
    // with no per-job subfolder, so the folder can never map to one job.
    if dir.ends_with('*') || has_parent_segment(dir) {
        return false;
    }
    if let Some(rest) = dir.strip_prefix("\\\\").or_else(|| dir.strip_prefix("//")) {
        let mut parts = rest.split(['\\', '/']);
        let Some(host) = parts.next() else {
            return false;
        };
        let Some(share) = parts.next() else {
            return false;
        };
        return !host.is_empty() && host != "." && !share.is_empty() && share != ".";
    }
    if dir.starts_with('/') {
        return !posix_parts(dir).is_empty();
    }
    matches!(
        dir.as_bytes(),
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
    )
}

pub(super) fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

fn slot_matches(slot_id: &str, slot_name: &str, handle: &TaskHandle) -> bool {
    if !handle.nzo_id.is_empty() {
        return slot_id == handle.nzo_id;
    }
    !handle.job_name.is_empty() && slot_name == handle.job_name
}

fn unique_queue_slot<'a>(
    slots: &'a [QueueSlot],
    handle: &TaskHandle,
) -> Result<Option<&'a QueueSlot>, SabnzbdError> {
    let mut matches = slots.iter().filter(|slot| {
        !slot.status.eq_ignore_ascii_case("deleted")
            && slot_matches(&slot.nzo_id, &slot.filename, handle)
    });
    let first = matches.next();
    if matches.next().is_some() {
        return Err(SabnzbdError::AmbiguousIdentity);
    }
    Ok(first)
}

/// Queue mapping: only true `Downloading` is active;
/// post-download phases hold the bar at 100% with `processing` (SABnzbd
/// zeroes the queue percentage during unpack, so surfacing it would show
/// a 0% regression).
fn queue_status(slot: &QueueSlot) -> TaskStatus {
    let state = slot.status.to_ascii_lowercase();
    let mb = to_float(&slot.mb);
    let mbleft = to_float(&slot.mbleft);
    let bytes_total = (mb * 1024.0 * 1024.0) as u64;
    let mut bytes_downloaded = ((mb - mbleft).max(0.0) * 1024.0 * 1024.0) as u64;
    let active = state == "downloading";
    let mut percent = to_int(&slot.percentage) as f64;
    let status = if QUEUE_NOT_ACTIVE.contains(&state.as_str()) {
        "queued"
    } else if active {
        "downloading"
    } else {
        percent = 100.0;
        bytes_downloaded = bytes_total;
        "processing"
    };
    TaskStatus {
        status: status.to_owned(),
        files_total: 1,
        bytes_total,
        bytes_downloaded,
        progress_percent: percent,
        has_active_transfer: active,
        matched_transfers: 1,
        ..TaskStatus::default()
    }
}

/// History mapping: `Deleted` is a terminal failure
/// so the orchestrator fails over instead of polling to the deadline; the
/// fail message surfaces verbatim (disk-full classification lives in the
/// orchestrator, not here).
fn history_status(slot: &HistorySlot) -> TaskStatus {
    let state = slot.status.to_ascii_lowercase();
    if state == "deleted" {
        return TaskStatus {
            status: "failed".to_owned(),
            error: Some("job removed from SABnzbd".to_owned()),
            matched_transfers: 1,
            ..TaskStatus::default()
        };
    }
    if state == "completed" {
        return TaskStatus {
            status: "completed".to_owned(),
            files_total: 1,
            files_completed: 1,
            bytes_total: slot.bytes,
            bytes_downloaded: slot.bytes,
            progress_percent: 100.0,
            matched_transfers: 1,
            ..TaskStatus::default()
        };
    }
    if state == "failed" {
        return TaskStatus {
            status: "failed".to_owned(),
            // Not verified: whether SABnzbd quotes the URL of a failed
            // addurl here. No recorded history has such a job (the mock
            // is shaped on 5.0.4) and checking needs a live failed add,
            // so the text is scrubbed either way.
            error: Some(if slot.fail_message.is_empty() {
                "download failed".to_owned()
            } else {
                redact_query_secrets(&slot.fail_message)
            }),
            bytes_total: slot.bytes,
            matched_transfers: 1,
            ..TaskStatus::default()
        };
    }
    TaskStatus {
        status: "processing".to_owned(),
        files_total: 1,
        bytes_total: slot.bytes,
        bytes_downloaded: slot.bytes,
        progress_percent: 100.0,
        matched_transfers: 1,
        ..TaskStatus::default()
    }
}

fn to_float(value: &str) -> f64 {
    value.trim().parse::<f64>().unwrap_or(0.0)
}

fn to_int(value: &str) -> i64 {
    value.trim().parse::<f64>().unwrap_or(0.0) as i64
}

/// Fold separators to posix before any remap: a
/// Windows-native SAB reports backslash paths.
/// `.` and `..` segments are dropped, so a storage path joined onto the
/// mount can never climb out of it.
pub(super) fn posix_parts(value: &str) -> Vec<String> {
    value
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .map(str::to_owned)
        .collect()
}

pub(super) fn strip_prefix<'a>(remote: &'a [String], complete: &[String]) -> Option<&'a [String]> {
    if remote.len() < complete.len() {
        return None;
    }
    if remote[..complete.len()] == complete[..] {
        Some(&remote[complete.len()..])
    } else {
        None
    }
}

/// Bounded walk for a directory under the mount whose path ends with the
/// storage-relative suffix (the category-subfolder mount: the mount IS
/// `complete_dir/<cat>`, so the stripped remainder still carries the
/// category component). Longest suffix wins; failure-path only; sync I/O
/// the caller offloads.
pub(super) fn suffix_walk(mount: &Path, relative: &[String]) -> Option<PathBuf> {
    let mount = mount.canonicalize().unwrap_or_else(|_| mount.to_path_buf());
    let suffixes: Vec<String> = (0..relative.len())
        .map(|index| relative[index..].join("/"))
        .collect();
    let mut best: Option<PathBuf> = None;
    let mut best_len = 0;
    let mut seen_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut stack = vec![mount.clone()];
    let mut seen = 0usize;
    while let Some(current) = stack.pop() {
        let current = current.canonicalize().unwrap_or(current);
        if !current.starts_with(&mount) || !seen_dirs.insert(current.clone()) {
            continue;
        }
        let relative_posix = current
            .strip_prefix(&mount)
            .unwrap_or_else(|_| Path::new(""))
            .to_string_lossy()
            .replace('\\', "/");
        for suffix in &suffixes {
            if relative_posix == *suffix || relative_posix.ends_with(&format!("/{suffix}")) {
                if suffix.len() >= best_len {
                    best_len = suffix.len();
                    best = Some(current.clone());
                }
                break;
            }
        }
        let entries = std::fs::read_dir(&current).map(|entries| entries.collect::<Vec<_>>());
        let Ok(entries) = entries else { continue };
        for entry in entries {
            seen += 1;
            if seen > REMAP_WALK_BUDGET {
                return best;
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                stack.push(entry.path());
            }
        }
    }
    best
}

/// Whether the job folder holds a file at any depth, or `None` when the
/// folder is not there. The folder is placed against the mount first, so a
/// job folder that is (or sits under) a link is never read, and a link
/// inside it is neither followed nor counted. A folder that exists but
/// cannot be read still proves the mount maps, so it reads as no file.
/// Blocking.
fn dir_has_file(mount: &Path, folder: &Path) -> Option<bool> {
    let Place::Inside(real) = place(folder, &[DownloadsFolder::new(mount.to_path_buf())]) else {
        return None;
    };
    match std::fs::symlink_metadata(&real) {
        Ok(meta) if meta.is_dir() => Some(mount_has_any_file(&real)),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::debug!(%error, folder = %real.display(), "job folder unreadable");
            Some(false)
        }
    }
}

fn mount_has_any_file(mount: &Path) -> bool {
    let mut stack = vec![mount.to_path_buf()];
    let mut seen = 0usize;
    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => return false,
        };
        for entry in entries {
            seen += 1;
            if seen > MOUNT_PROBE_BUDGET {
                return true;
            }
            let Ok(entry) = entry else { continue };
            // The entry's own type: a link is neither followed nor counted.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() {
                return true;
            }
            if kind.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_storage_path_cannot_climb_out_of_the_mount() {
        assert_eq!(
            posix_parts("/complete/../../etc/./job\\..\\x"),
            ["complete", "etc", "job", "x"]
        );
    }

    #[test]
    fn only_a_document_rooted_in_nzb_looks_like_one() {
        const DOCTYPE: &str = r#"<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd">"#;
        let long_comment = format!("<!-- {} -->", "x".repeat(2_000));
        let truncated_prologue = format!(
            r#"<?xml version="1.0"?><!-- {}"#,
            "x".repeat(NZB_HEAD_BYTES)
        );
        let nzbs = [
            r#"<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file/></nzb>"#.to_owned(),
            format!(r#"<?xml version="1.0" encoding="utf-8"?>{DOCTYPE}<nzb>"#),
            format!("<?xml version=\"1.0\"?>\r\n{DOCTYPE}\r\n<nzb>"),
            format!("\u{feff}<?xml version=\"1.0\"?>{DOCTYPE}<nzb>"),
            "  \n<?XML version=\"1.0\"?><NZB>".to_owned(),
            r#"<?xml version="1.0"?><n:nzb xmlns:n="http://www.newzbin.com/DTD/2003/nzb">"#
                .to_owned(),
            r#"<?xml version="1.0"?><!-- <error code="300"/> --><nzb>"#.to_owned(),
            format!(r#"<?xml version="1.0"?>{long_comment}{DOCTYPE}<nzb>"#),
            r#"<?xml version="1.0"?><!DOCTYPE nzb [ <!ENTITY a "x>y"> ]><nzb>"#.to_owned(),
            // The head fills NZB_HEAD_BYTES inside the prologue: the earlier test decides.
            truncated_prologue[..NZB_HEAD_BYTES].to_owned(),
            "text ahead <nzb>".to_owned(),
        ];
        for nzb in &nzbs {
            assert!(looks_like_nzb(nzb.as_bytes()), "{nzb:.80}");
        }
        let others = [
            r#"<?xml version="1.0" encoding="UTF-8"?><error code="300" description="No such item"/>"#.to_owned(),
            "<?xml version=\"1.0\"?>\n<error code=\"300\"/>".to_owned(),
            "\u{feff}<?xml version=\"1.0\"?><ERROR code=\"300\"/>".to_owned(),
            r#"<?xml version="1.0"?><newznab:error code="300"/>"#.to_owned(),
            format!(r#"<?xml version="1.0"?>{long_comment}<error code="300"/>"#),
            r#"<?xml version="1.0"?>No such item"#.to_owned(),
            r#"<?xml version="1.0"?><rss><nzb/></rss>"#.to_owned(),
            "<html><body>API limit reached</body></html>".to_owned(),
            r#"{"error":"nzb"}"#.to_owned(),
            String::new(),
        ];
        for other in &others {
            assert!(!looks_like_nzb(other.as_bytes()), "{other:.80}");
        }
    }

    #[test]
    fn a_missing_release_is_told_from_a_refusal() {
        let gone = br#"<?xml version="1.0"?><error code="300" description="No such item"/>"#;
        let key =
            br#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#;
        let limit =
            br#"<?xml version="1.0"?><error code="500" description="Request limit reached"/>"#;
        let disabled =
            br#"<?xml version="1.0"?><error code="410" description="Indexer is disabled"/>"#;
        for (status, body, expected) in [
            (404, &b""[..], true),
            (410, b"", true),
            (404, b"<html>", true),
            (400, gone, true),
            (422, gone, true),
            (404, limit, false),
            (404, key, false),
            (410, disabled, false),
            (410, limit, false),
            (400, key, false),
            (400, b"", false),
            (401, gone, false),
            (403, gone, false),
            (429, gone, false),
            (500, gone, false),
            (503, gone, false),
        ] {
            assert_eq!(release_gone_status(status, body), expected, "{status}");
        }
    }

    #[test]
    fn a_body_is_scrubbed_before_it_is_cut() {
        let key = "0123456789abcdef0123456789abcdef";
        let body = format!("{}https://x/fetch/{key}", "-".repeat(180));
        let snippet = snippet_of(body.as_bytes());
        assert!(!snippet.contains("0123"), "{snippet}");
    }

    #[test]
    fn is_absolute_dir_accepts_only_safe_absolute_roots() {
        for valid in [
            "/media/music/complete",
            "/media/music/complete/",
            "D:\\Music\\Complete",
            "D:/Music/Complete",
            "\\\\nas\\music",
            "//nas/music",
            "\\\\nas\\music\\sub",
        ] {
            assert!(is_absolute_dir(valid), "expected valid: {valid:?}");
        }
        for invalid in [
            "",
            "music",
            "/",
            "\\",
            "/.",
            "/..",
            "/media/music/..",
            "D:\\Music\\..",
            "\\\\nas\\music\\..",
            "/media/music/complete*",
            "/media/music/complete/*",
            "D:music",
            "\\music",
            "\\\\nas",
            "\\\\nas\\",
            "//nas",
            "//nas/.",
        ] {
            assert!(!is_absolute_dir(invalid), "expected invalid: {invalid:?}");
        }
    }

    #[test]
    fn exact_local_storage_rejects_empty_root_parent_segments_and_siblings() {
        let mount = Path::new("/mount");
        assert_eq!(
            exact_local_storage(
                mount,
                "/media/music/complete/",
                "/media/music/complete/droppedneedle-t1-0",
            ),
            Some(PathBuf::from("/mount/droppedneedle-t1-0"))
        );
        assert_eq!(
            exact_local_storage(
                mount,
                "D:\\Music\\Complete",
                "D:\\Music\\Complete\\droppedneedle-t1-0",
            ),
            Some(PathBuf::from("/mount/droppedneedle-t1-0"))
        );
        assert_eq!(
            exact_local_storage(
                mount,
                "\\\\nas\\music",
                "\\\\nas\\music\\droppedneedle-t1-0",
            ),
            Some(PathBuf::from("/mount/droppedneedle-t1-0"))
        );
        assert_eq!(
            exact_local_storage(
                Path::new(""),
                "/media/music/complete",
                "/media/music/complete/droppedneedle-t1-0",
            ),
            None,
            "empty mount must never probe relative to the working directory"
        );
        for (root, storage) in [
            ("/", "/media/music/complete/droppedneedle-t1-0"),
            ("\\", "/media/music/complete/droppedneedle-t1-0"),
            ("/.", "/media/music/complete/droppedneedle-t1-0"),
            ("/..", "/media/music/complete/droppedneedle-t1-0"),
            (
                "/media/music/..",
                "/media/music/complete/droppedneedle-t1-0",
            ),
            (
                "/media/music/complete",
                "/media/music/complete/../other/droppedneedle-t1-0",
            ),
            (
                "/media/music/complete",
                "/media/music/complete-2/droppedneedle-t1-0",
            ),
            ("/media/music/complete", "/media/music/complete"),
        ] {
            assert_eq!(
                exact_local_storage(mount, root, storage),
                None,
                "expected None for root={root:?}, storage={storage:?}"
            );
        }
    }

    #[test]
    fn category_dir_prefers_exact_name_before_case_folding() {
        let categories = vec![
            Category {
                name: "AUDIO".to_owned(),
                dir: "/media/folded".to_owned(),
                ..Category::default()
            },
            Category {
                name: "audio".to_owned(),
                dir: "/media/exact".to_owned(),
                ..Category::default()
            },
        ];
        assert_eq!(category_dir(&categories, "audio"), Some("/media/exact"));
        assert_eq!(category_dir(&categories, "Audio"), Some("/media/folded"));
        assert_eq!(category_dir(&categories, ""), None);
    }
}
