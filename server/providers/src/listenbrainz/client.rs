//! Core ListenBrainz client: listens, exports, metadata, submissions, and wire helpers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::RequestPriority;
use crate::cache::{Policy, ProviderCacheStore};
use crate::client::header_safe_token;
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{PayloadKind, ProviderError};
use crate::executor::{Answer, DownloadError, Executor, Reply, Request, Url, standard_classify};

use super::models::{
    ExportAnswer, ExportListAnswer, ListensPageAnswer, ListensPageItem, ReleaseGroupEntry,
    ReleaseGroupMetadataAnswer, SubmitAnswer, SubmitStatus, TagItem,
};
use super::types::{
    AskedExport, GenreTag, LABS_SOURCE, ListenBrainzCredentials, ListenBrainzExport, ListensPage,
    MAX_GENRE_IDS, MAX_LISTENS_PAGE, RELEASE_GROUP_BATCH, ReleaseGroupMetadata, SOURCE, SPEC,
    UNUSABLE_ADDRESS, recording_group_key, release_group_genres_key, window_spent, with_token,
};

/// ListenBrainz client over the ListenBrainz executor, and the labs
/// executor beside it. Built once with the providers; every call names its
/// priority. Clones share the labs rest.
#[derive(Debug, Clone)]
pub struct ListenBrainzClient {
    pub(super) executor: Executor,
    base: Option<Url>,
    pub(super) labs: Executor,
    pub(super) labs_base: Option<Url>,
    /// Until when labs reads rest after a failed one, in milliseconds.
    pub(super) labs_rests_until: Arc<Mutex<Option<i64>>>,
}

impl ListenBrainzClient {
    /// The client sending through `executor` to the API root at `base_url`,
    /// and through `labs` to the labs root at `labs_url`.
    #[must_use]
    pub fn new(executor: Executor, base_url: &str, labs: Executor, labs_url: &str) -> Self {
        let base = web_root(base_url);
        if base.is_none() {
            tracing::error!("the ListenBrainz address is not an http or https URL");
        }
        let labs_base = web_root(labs_url);
        if labs_base.is_none() {
            tracing::error!("the ListenBrainz labs address is not an http or https URL");
        }
        Self {
            executor,
            base,
            labs,
            labs_base,
            labs_rests_until: Arc::default(),
        }
    }

    /// The executor every ListenBrainz request goes through.
    #[must_use]
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// The listens of `username` after `min_ts` (unix seconds, not
    /// including it), at most `count` of them and never more than
    /// [`MAX_LISTENS_PAGE`]: the oldest ones after it, answered newest
    /// first (`GET /1/user/{user}/listens` with `min_ts`). Each is checked
    /// as an export line is. A page as long as asked for may have more
    /// after [`ListensPage::newest_at`].
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for an empty username or a `min_ts` that
    /// is not positive (ListenBrainz reads a zero as none and answers the
    /// newest listens), nothing sent; [`ProviderError::Payload`] for a page
    /// with items of which none is a listen to keep, a changed answer and
    /// never "no listens"; otherwise the typed failure of the call.
    pub async fn listens_after(
        &self,
        username: &str,
        min_ts: i64,
        count: u32,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<ListensPage, ProviderError> {
        if username.is_empty() {
            return Err(invalid("a listens read needs a username"));
        }
        if min_ts <= 0 {
            return Err(invalid("a listens read needs a positive min_ts"));
        }
        let (count, min_ts) = (count.min(MAX_LISTENS_PAGE).to_string(), min_ts.to_string());
        let request = self.get(
            &["1", "user", username, "listens"],
            &[("min_ts", &min_ts), ("count", &count)],
            creds,
        )?;
        let reply = self.send(request, priority).await?;
        let answer: ListensPageAnswer = decode(&reply)?;
        let mut page = ListensPage {
            read: answer.payload.listens.len(),
            ..ListensPage::default()
        };
        for item in answer.payload.listens {
            let ListensPageItem::Listen(line) = item else {
                page.skipped += 1;
                continue;
            };
            page.newest_at = page.newest_at.max(Some(line.listened_at));
            match line.listen() {
                Ok(listen) => page.listens.push(listen),
                Err(_) => page.skipped += 1,
            }
        }
        // A page that holds items but no listen to keep would move the
        // cursor past what it never kept.
        if page.read > 0 && page.listens.is_empty() {
            note_shape(SOURCE, "no item on a listens page reads as a listen");
            return Err(ProviderError::Payload {
                provider: SOURCE,
                kind: PayloadKind::Contract,
                message: "no item on the page reads as a listen".to_owned(),
            });
        }
        Ok(page)
    }

    /// The token's account's exports, newest first (`GET /1/export/list`).
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a token, nothing sent;
    /// otherwise the typed failure of the call.
    pub async fn exports(
        &self,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<ListenBrainzExport>, ProviderError> {
        let request = self.get(&["1", "export", "list"], &[], with_token(creds)?)?;
        let reply = self.send(request, priority).await?;
        let answer: ExportListAnswer = decode(&reply)?;
        Ok(answer.into_iter().map(ListenBrainzExport::from).collect())
    }

    /// Ask for an export of the token's account (`POST /1/export/`): its
    /// whole history, or its listens from `start_time` (unix seconds) on.
    /// A state-changing call, sent once. ListenBrainz keeps one pending
    /// export an account and, while one waits, answers
    /// [`AskedExport::AlreadyPending`]: the caller lists them and takes
    /// that one.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a token, nothing sent;
    /// [`ProviderError::BadRequest`] for a range or body ListenBrainz
    /// refused; otherwise the typed failure of the call.
    pub async fn create_export(
        &self,
        start_time: Option<i64>,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<AskedExport, ProviderError> {
        let body = match start_time {
            Some(start) => serde_json::json!({ "start_time": start }),
            None => serde_json::json!({}),
        };
        let request = self
            .post(&["1", "export"], &body, with_token(creds)?)?
            .trailing_slash();
        let reply = self.send(request, priority).await?;
        if export_pending(&reply) {
            return Ok(AskedExport::AlreadyPending);
        }
        let answer: ExportAnswer = decode(&reply)?;
        Ok(AskedExport::Asked(answer.into()))
    }

    /// Where one export stands (`GET /1/export/{id}`). An id that is not
    /// the token's account's, or no longer kept, is
    /// [`ProviderError::NotFound`].
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotConfigured`] without a token, nothing sent;
    /// otherwise the typed failure of the call.
    pub async fn export(
        &self,
        export_id: i64,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<ListenBrainzExport, ProviderError> {
        let id = export_id.to_string();
        let request = self.get(&["1", "export", &id], &[], with_token(creds)?)?;
        let reply = self.send(request, priority).await?;
        let answer: ExportAnswer = decode(&reply)?;
        Ok(answer.into())
    }

    /// Download a completed export's ZIP (`GET /1/export/{id}/download`) to
    /// `to`, streamed, under `cap` bytes and within `deadline`. One not
    /// completed, gone or not the token's account's is
    /// [`ProviderError::NotFound`].
    ///
    /// # Errors
    ///
    /// [`DownloadError::Provider`] with [`ProviderError::NotConfigured`]
    /// without a token (nothing sent) or the typed failure of the call;
    /// [`DownloadError::Write`] when the file could not be written.
    pub async fn download_export(
        &self,
        export_id: i64,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
        to: &std::path::Path,
        (cap, deadline): (u64, Duration),
    ) -> Result<u64, DownloadError> {
        let id = export_id.to_string();
        let request = Request::get(self.base()?, &["1", "export", &id, "download"], &[])
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?
            .header("accept", "application/zip");
        let request = with_headers(request, with_token(creds)?.user_token.as_deref())?;
        let written = self
            .executor
            .download(request, priority, to, (cap, deadline), window_spent)
            .await?;
        Ok(written)
    }

    /// Resolve recording MBIDs to release-group MBIDs (`POST
    /// /1/metadata/recording/` with `inc=release`). MBIDs absent from the
    /// answer are left out.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn recording_release_groups(
        &self,
        recording_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, String>, ProviderError> {
        Ok(self
            .recording_metadata(recording_mbids, "release", creds, priority)
            .await?
            .into_iter()
            .filter_map(|(mbid, metadata)| Some((mbid, metadata.release?.release_group_mbid)))
            .collect())
    }

    /// [`recording_release_groups`](Self::recording_release_groups) through
    /// `cache`, each recording kept on its own under
    /// [`recording_group_key`], so only recordings never seen go out.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn cached_recording_groups(
        &self,
        cache: &ProviderCacheStore,
        recording_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, String>, ProviderError> {
        cache
            .fetch_each(
                recording_mbids,
                recording_group_key,
                Policy::RECORDING_TO_GROUP,
                |missing| async move {
                    self.recording_release_groups(&missing, creds, priority)
                        .await
                },
            )
            .await
    }

    /// Genre tags for release-group MBIDs (`GET /1/metadata/release_group/`
    /// with comma-separated ids and `inc=artist tag release`). Calls batch
    /// at 25 ids; an MBID ListenBrainz does not know is left out of its
    /// answer and gets an empty tag list. This endpoint is GET only: unlike
    /// the recording endpoint it answered a POST with 405 (seen 2026-07-21).
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for more than [`MAX_GENRE_IDS`] ids
    /// (nothing is sent), a payload error when a batch answers 204 or does
    /// not decode, otherwise the typed failure of the call.
    pub async fn release_group_genres(
        &self,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupMetadata>, ProviderError> {
        let unique = unique_trimmed(release_group_mbids);
        let mut known = self.known_genres(&unique, creds, priority).await?;
        Ok(unique
            .into_iter()
            .map(|mbid| {
                let metadata = known.remove(&mbid).unwrap_or_default();
                (mbid, metadata)
            })
            .collect())
    }

    /// [`release_group_genres`](Self::release_group_genres) through
    /// `cache`, each release group kept on its own under
    /// [`release_group_genres_key`], so only groups not held go out. An id
    /// the answer leaves out is kept as "nothing there", for the miss time,
    /// rather than as a group with no tags.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn cached_release_group_genres(
        &self,
        cache: &ProviderCacheStore,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupMetadata>, ProviderError> {
        cache
            .fetch_each(
                release_group_mbids,
                release_group_genres_key,
                Policy::LISTENBRAINZ_RELEASE_GROUP,
                |missing| async move {
                    self.known_genres(&unique_trimmed(&missing), creds, priority)
                        .await
                },
            )
            .await
    }

    /// Genre tags of the release groups ListenBrainz knows among `unique`;
    /// the ones it left out are absent from the map.
    async fn known_genres(
        &self,
        unique: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupMetadata>, ProviderError> {
        if unique.len() > MAX_GENRE_IDS {
            return Err(invalid("too many release groups for one genre lookup"));
        }
        let mut resolved: HashMap<String, ReleaseGroupMetadata> = HashMap::new();
        let mut sorted = unique.to_vec();
        sorted.sort();
        for batch in sorted.chunks(RELEASE_GROUP_BATCH) {
            let ids = batch.join(",");
            let request = self
                .get(
                    &["1", "metadata", "release_group"],
                    &[
                        ("release_group_mbids", ids.as_str()),
                        ("inc", "artist tag release"),
                    ],
                    creds,
                )?
                .trailing_slash();
            // No payload at all is an upstream failure, not an empty answer.
            let Some(mut answer) = self
                .read::<ReleaseGroupMetadataAnswer>(request, priority)
                .await?
            else {
                return Err(ProviderError::Payload {
                    provider: SOURCE,
                    kind: crate::PayloadKind::Contract,
                    message: "ListenBrainz returned no release-group metadata".to_owned(),
                });
            };
            for mbid in batch {
                if let Some(entry) = answer.remove(mbid) {
                    resolved.insert(mbid.clone(), release_group_metadata(entry));
                }
            }
        }
        Ok(resolved)
    }

    /// Submit listens for the token's account (`POST /1/submit-listens`).
    /// `listens` is the JSON document. Sent once: a submission is never
    /// repeated here, the caller's queue decides about another try. It
    /// counts as taken only when the answer says so.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for a token that cannot ride in a header
    /// (nothing is sent), [`ProviderError::Payload`] for a success that does
    /// not say the listens were taken, otherwise the typed failure of the
    /// call.
    pub async fn submit_listens(
        &self,
        token: &str,
        listens: Vec<u8>,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let request = Request::post_json(self.base()?, &["1", "submit-listens"], listens)
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?;
        if token.is_empty() {
            return Err(invalid("a submission needs a token"));
        }
        let request = with_headers(request.header("accept", "application/json"), Some(token))?;
        let reply = self.send(request, priority).await?;
        let SubmitAnswer {
            status: SubmitStatus::Ok,
        } = decode(&reply)?;
        Ok(())
    }

    /// A GET of `segments` under the API root, with the headers every call
    /// carries.
    pub(super) fn get(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        creds: &ListenBrainzCredentials,
    ) -> Result<Request, ProviderError> {
        let request = Request::get(self.base()?, segments, query)
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?
            .header("accept", "application/json")
            .header("content-type", "application/json");
        with_headers(request, creds.user_token.as_deref())
    }

    /// A POST of a JSON document under the API root, with the headers
    /// every call carries.
    pub(super) fn post(
        &self,
        segments: &[&str],
        body: &impl serde::Serialize,
        creds: &ListenBrainzCredentials,
    ) -> Result<Request, ProviderError> {
        let json = serde_json::to_vec(body).map_err(|_| invalid("the request did not encode"))?;
        let request = Request::post_json(self.base()?, segments, json)
            .map_err(|_| invalid(UNUSABLE_ADDRESS))?
            .header("accept", "application/json");
        with_headers(request, creds.user_token.as_deref())
    }

    /// Send one request to the API root, through [`send_on`].
    pub(super) async fn send(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Reply, ProviderError> {
        send_on(&self.executor, request, priority).await
    }

    /// Send one read and decode its body as `T`. `None` is a 204:
    /// ListenBrainz is still computing.
    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Option<T>, ProviderError> {
        let reply = self.send(request, priority).await?;
        if reply.status() == 204 {
            return Ok(None);
        }
        decode(&reply).map(Some)
    }

    /// [`read`](Self::read) for an answer whose emptiness gets kept. A 204
    /// carries a note, so nothing is stored.
    pub(super) async fn read_unconfirmed<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Option<T>, ProviderError> {
        let answer = self.read(request, priority).await?;
        if answer.is_none() {
            record_current(SOURCE, IntegrationStatus::Degraded, false);
        }
        Ok(answer)
    }

    fn base(&self) -> Result<&Url, ProviderError> {
        self.base.as_ref().ok_or_else(|| invalid(UNUSABLE_ADDRESS))
    }
}

/// `address` as an API root: an http or https URL that can carry a path.
fn web_root(address: &str) -> Option<Url> {
    Url::parse(address.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base())
}

/// Send one request through `executor`. An answer that says the rate
/// window is spent, a refusal included, rests the bucket until the window
/// resets, as the API docs ask.
pub(super) async fn send_on(
    executor: &Executor,
    request: Request,
    priority: RequestPriority,
) -> Result<Reply, ProviderError> {
    let reply = executor.send(request, priority).await?;
    if let Some(wait) = window_spent(&reply) {
        executor.limiter().cool_down(wait.min(SPEC.retry_after_cap));
    }
    // A refusal `classify` passed back for its headers (no other 4xx
    // gets here). The standard rules read the time only for 429 and
    // 503, and neither is passed back.
    if (400..500).contains(&reply.status()) && !export_pending(&reply) {
        standard_classify(&Answer {
            reply: &reply,
            now_unix: 0,
        })?;
    }
    Ok(reply)
}

/// Whether `reply` is the 400 an export request gets while the account's
/// one pending export waits. ListenBrainz words it "Data export already
/// requested." (`webserver/views/export_api.py`, read at
/// listenbrainz-server 6a2ea2a24 on 2026-11-23); any other 400 to the
/// request is a body or range it refused.
pub(super) fn export_pending(reply: &Reply) -> bool {
    reply.status() == 400
        && String::from_utf8_lossy(reply.bytes()).contains("Data export already requested")
}

/// `request` with `Authorization: Token <token>` when a token is given.
/// A token that cannot ride in a header is refused before sending.
fn with_headers(request: Request, token: Option<&str>) -> Result<Request, ProviderError> {
    match token.filter(|token| !token.is_empty()) {
        None => Ok(request),
        Some(token) if header_safe_token(token) => {
            Ok(request.header("authorization", format!("Token {token}")))
        }
        Some(_) => Err(invalid("the token cannot be sent in a header")),
    }
}

/// Decode `reply` as `T`. A body that does not decode is a payload error,
/// noted for the request.
pub(super) fn decode<T: DeserializeOwned>(reply: &Reply) -> Result<T, ProviderError> {
    decode_from(reply, SOURCE)
}

/// [`decode`] for an answer from `provider`.
pub(super) fn decode_from<T: DeserializeOwned>(
    reply: &Reply,
    provider: &'static str,
) -> Result<T, ProviderError> {
    reply
        .json::<T>()
        .inspect_err(|error| note_shape(provider, &error.to_string()))
}

/// An answer that did not have the expected shape: the service answered,
/// so it is noted for the request but never counted as an outage.
fn note_shape(provider: &'static str, cause: &str) {
    tracing::debug!(provider, cause, "ListenBrainz answer had no usable shape");
    record_current(provider, IntegrationStatus::Error, true);
}

fn invalid(reason: &'static str) -> ProviderError {
    ProviderError::Invalid {
        provider: SOURCE,
        reason,
    }
}

pub(super) fn labs_invalid(reason: &'static str) -> ProviderError {
    ProviderError::Invalid {
        provider: LABS_SOURCE,
        reason,
    }
}

/// Non-blank trimmed text, or `None`.
pub(super) fn non_blank(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// One genre tag; a blank tag is skipped.
fn genre_tag(item: TagItem) -> Option<GenreTag> {
    if item.tag.trim().is_empty() {
        return None;
    }
    Some(GenreTag {
        tag: item.tag,
        count: item.count,
        genre_mbid: non_blank(item.genre_mbid),
    })
}

/// The tags of one release group and its artists.
/// The ids once each, trimmed, blanks dropped, in first-seen order.
pub(super) fn unique_trimmed(ids: &[String]) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for mbid in ids {
        let trimmed = mbid.trim();
        if !trimmed.is_empty() && !unique.iter().any(|known| known == trimmed) {
            unique.push(trimmed.to_owned());
        }
    }
    unique
}

fn release_group_metadata(entry: ReleaseGroupEntry) -> ReleaseGroupMetadata {
    let tags = entry.tag.unwrap_or_default();
    ReleaseGroupMetadata {
        artist_tags: tags.artist.into_iter().filter_map(genre_tag).collect(),
        release_group_tags: tags
            .release_group
            .into_iter()
            .filter_map(genre_tag)
            .collect(),
    }
}
