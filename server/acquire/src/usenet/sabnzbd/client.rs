//! Raw SABnzbd HTTP API client, direct NZB fetching, and response parsing.

use std::time::Duration;

use futures_util::TryStreamExt as _;
use reqwest::Client;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::multipart::{Form, Part};

use super::error::{
    HOSTNAME_REFUSED, MAX_SABNZBD_BODY_BYTES, NzbFetchError, SabnzbdError, redact_query_secrets,
};
use crate::client_error::{ClientError, Service, retry_after};
use crate::http::{check_and_read, join_url, retrying};
use crate::usenet::sabnzbd_models::{
    AddResponse, CategoriesReply, Config, ConfigReply, History, HistoryReply, Queue, QueueReply,
    StatusReply, VersionReply,
};
use droppedneedle_kernel::http_client::{
    BodyError, check_web_url, is_public_ip, is_public_lookup_error, read_capped, transport_error,
    url_is_always_blocked_literal, url_is_non_public_literal, web_hop,
};
use droppedneedle_providers::executor::decode_failure;
use droppedneedle_providers::newznab::{MAX_NZB_BYTES, other_error_answer, release_gone};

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
pub(in crate::usenet) async fn fetch_nzb(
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
async fn response_snippet(response: reqwest::Response) -> String {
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
pub(super) const NZB_HEAD_BYTES: usize = 16 * 1024;

/// Whether an answer to an NZB fetch says the release is gone: HTTP 404 or
/// 410 (unless the body is an `<error>` with another code, which speaks
/// about the request), or another 4xx that carries `<error code="300">`. A
/// refused key (401, 403) and a rate limit (429) never are.
pub(super) fn release_gone_status(status: u16, body: &[u8]) -> bool {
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
pub(super) fn looks_like_nzb(head: &[u8]) -> bool {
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

/// Redirects a direct NZB fetch follows at most, as an indexer's grab does.
const MAX_GRAB_HOPS: usize = 5;

/// The bytes, when they are a real NZB and not an indexer's error page.
pub(super) fn checked_nzb(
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
