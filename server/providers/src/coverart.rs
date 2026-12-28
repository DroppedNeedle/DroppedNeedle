//! Cover Art Archive provider client: front covers.
//!
//! Image bytes pass through untouched: originals may be PNG, so the client
//! never assumes JPEG.
//!
//! Every request goes through the archive's [`Executor`], which paces at
//! the `coverartarchive` row of the rate table and the caller's priority.
//! The archive answers covers with a redirect to archive.org; each hop
//! passes [`check_redirect_hop`] and is not paced, so one cover costs one
//! token.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::RequestPriority;
use crate::cache::{CacheKey, Fetched, Policy, ProviderCacheStore, Source};
use crate::error::{PayloadKind, ProviderError};
use crate::executor::{
    Answer, Backoff, Executor, RedirectRule, Redirects, Reply, Request, Spec, Url, WEB_PAGE_REST,
    reject_web_page, standard_classify,
};
use crate::musicbrainz::is_valid_mbid;

/// Cover Art Archive root.
pub const COVER_ART_ARCHIVE_BASE: &str = "https://coverartarchive.org";
/// The provider name errors carry, and the archive's rate row.
pub const SOURCE: &str = "coverartarchive";
/// Largest body read from the archive: the biggest cap any caller applies
/// (artwork bytes). A larger body is never
/// buffered whole.
pub const TRANSPORT_MAX_BODY_BYTES: usize = 20 * 1024 * 1024;
/// Deadline for one original (full-size) cover. Originals run to many
/// megabytes and the archive's storage nodes can send one slowly, so it
/// gets longer than [`SPEC`]'s 30 seconds; thumbnails keep those.
pub const ORIGINAL_DEADLINE: Duration = Duration::from_secs(120);
/// Redirect hops followed for one request before giving up.
pub const MAX_REDIRECT_HOPS: usize = 5;
/// Largest JSON image-listing response accepted from Cover Art Archive.
pub const MAX_INDEX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum images surfaced per release or release-group listing.
pub const MAX_INDEX_IMAGES: usize = 12;

/// The archive on the wire: standard statuses, and at most 30 seconds for
/// a rate limit that names its wait.
///
/// The archive's API page documents no rate limit, only that some
/// endpoints answer 503 to a user over a limit (Cover_Art_Archive/API, read
/// 2026-10-18). A headerless 429 is the MetaBrainz gateway's answer (seen
/// 2026-10-20 from api.listenbrainz.org, lasting tens of minutes), and a
/// burst of cover fetches has met a five-minute refusal from every
/// MetaBrainz host, this one included. So a 429 that names no wait rests
/// the row at least a minute, then at least two, doubling while they keep
/// coming (jittered upward, by at most the same again), up to fifteen
/// minutes.
/// A 2xx web page where an image belongs is an outage resting the archive
/// row alone for [`WEB_PAGE_REST`] (30 s). 4xx HTML from CAA and archive.org
/// stays on standard status rules so dark items and 404s keep their meaning.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(30),
    max_body: TRANSPORT_MAX_BODY_BYTES,
    retry_after_default: Backoff::ExponentialAtLeast {
        base: Duration::from_secs(60),
        max: Duration::from_secs(15 * 60),
    },
    retry_after_cap: Duration::from_secs(30),
    classify,
};

fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    reject_web_page(answer, WEB_PAGE_REST, false)?;
    standard_classify(answer)
}

/// Redirects stay on the archive hosts.
static HOPS: RedirectRule = RedirectRule {
    max_hops: MAX_REDIRECT_HOPS,
    next: |_, next| check_redirect_hop(next),
    foreign: is_storage_node,
};

/// Whether a hop goes to one of the Internet Archive's storage nodes (such
/// as `ia600508.us.archive.org` or `dn720905.ca.archive.org`, both seen on
/// 2026-10-22), which hold the image files. One failing node says nothing
/// about the archive; `archive.org` itself and the archive's own hosts are
/// the provider.
fn is_storage_node(_origin: &Url, url: &Url) -> bool {
    url.domain().is_some_and(|host| {
        let host = host.to_ascii_lowercase();
        host != "archive.org" && host.ends_with(".archive.org")
    })
}

/// Which entity the artwork was listed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    /// Exact release: artwork belongs to this edition.
    Release,
    /// Release group: images come from a representative release and must
    /// be labelled release-group fallback, never exact-edition artwork.
    ReleaseGroup,
}

impl EntityKind {
    /// Path segment for the listing URL.
    pub fn path(&self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::ReleaseGroup => "release-group",
        }
    }

    /// Source label distinguishing exact from fallback artwork.
    pub fn source(&self) -> &'static str {
        match self {
            Self::Release => "cover_art_archive_release",
            Self::ReleaseGroup => "cover_art_archive_release_group",
        }
    }
}

/// Download size: the original file or one thumbnail width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadSize {
    /// Original file as uploaded (any raster format).
    Full,
    /// 1200px thumbnail.
    Size1200,
    /// 500px thumbnail.
    Size500,
    /// 250px thumbnail.
    Size250,
}

impl DownloadSize {
    /// The size as the archive names its thumbnails.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Size1200 => "1200",
            Self::Size500 => "500",
            Self::Size250 => "250",
        }
    }
}

/// One verified image entry from Cover Art Archive's JSON index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaaImage {
    /// Archive image identifier (normalized from JSON integer or string).
    pub id: String,
    /// Marked as front cover in CAA metadata.
    pub front: bool,
    /// Marked as back cover in CAA metadata.
    pub back: bool,
    /// Cover Art Archive type tags (e.g. `Front`, `Back`, `Booklet`).
    pub types: Vec<String>,
    /// Optional uploader comment.
    pub comment: String,
    /// Verified `https://` full-size image URL on CAA/archive.org.
    pub image_url: String,
    /// Verified `https://` thumbnail URL on CAA/archive.org.
    pub thumbnail_url: String,
}

#[derive(Debug, Deserialize)]
struct RawCaaIndex {
    #[serde(default)]
    images: Vec<RawCaaImage>,
}

#[derive(Debug, Deserialize)]
struct RawCaaImage {
    #[serde(deserialize_with = "deserialize_string_or_u64")]
    id: String,
    #[serde(default)]
    front: bool,
    #[serde(default)]
    back: bool,
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    comment: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    thumbnails: HashMap<String, String>,
}

fn deserialize_string_or_u64<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrU64;

    impl serde::de::Visitor<'_> for StringOrU64 {
        type Value = String;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a string or unsigned integer image id")
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<String, E> {
            Ok(value.to_string())
        }

        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<String, E> {
            if value >= 0 {
                Ok(value.to_string())
            } else {
                Err(E::custom("negative image id"))
            }
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<String, E> {
            Ok(value.trim().to_owned())
        }

        fn visit_string<E: serde::de::Error>(self, value: String) -> Result<String, E> {
            Ok(value.trim().to_owned())
        }
    }

    deserializer.deserialize_any(StringOrU64)
}

fn parse_archive_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    check_redirect_hop(&url).map(String::from)
}

fn parse_caa_images(body: &[u8]) -> Result<Vec<CaaImage>, ProviderError> {
    let raw: RawCaaIndex = serde_json::from_slice(body)
        .map_err(|_| contract("the Cover Art Archive listing is not valid JSON"))?;
    let mut parsed: Vec<CaaImage> = Vec::new();
    for entry in raw.images {
        if entry.id.is_empty() {
            continue;
        }
        let Some(image_url) = parse_archive_url(&entry.image) else {
            continue;
        };
        let thumbnail_url = ["500", "small", "250", "large"]
            .into_iter()
            .filter_map(|key| entry.thumbnails.get(key))
            .find_map(|raw_url| parse_archive_url(raw_url))
            .unwrap_or_else(|| image_url.clone());
        parsed.push(CaaImage {
            id: entry.id,
            front: entry.front,
            back: entry.back,
            types: entry.types,
            comment: entry.comment,
            image_url,
            thumbnail_url,
        });
    }
    parsed.sort_by_key(|img| {
        let has_front_type = img.types.iter().any(|t| t.eq_ignore_ascii_case("front"));
        (!img.front, !has_front_type)
    });
    let mut seen = HashSet::new();
    parsed.retain(|img| seen.insert(img.id.clone()));
    parsed.truncate(MAX_INDEX_IMAGES);
    Ok(parsed)
}

/// Downloaded artwork bytes with their effective content type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtworkBytes {
    /// Raw image bytes, untouched.
    pub bytes: Vec<u8>,
    /// Effective content type: the response header when it names a raster
    /// image, else the sniffed type, else the raw header.
    pub content_type: String,
}

/// Validate one artwork redirect target and return the https URL to
/// fetch next.
///
/// The location has already been joined onto the current URL as a parsed
/// URL, never matched as text, so fragments, queries, backslashes or
/// userinfo cannot smuggle another host past the check. It must be http or
/// https, carry no credentials, use a default port, and name the archive
/// (`coverartarchive.org`) or the Internet Archive (`archive.org` and its
/// subdomains) by domain; IP hosts are refused. The answer is the same URL
/// as https, without the fragment.
pub fn check_redirect_hop(next: &Url) -> Option<Url> {
    if !matches!(next.scheme(), "http" | "https") {
        return None;
    }
    if !next.username().is_empty() || next.password().is_some() {
        return None;
    }
    if !matches!(next.port(), None | Some(80) | Some(443)) {
        return None;
    }
    // `domain` is None for IP hosts.
    let host = next.domain()?.to_ascii_lowercase();
    let allowed =
        host == "coverartarchive.org" || host == "archive.org" || host.ends_with(".archive.org");
    if !allowed {
        return None;
    }
    let mut next = next.clone();
    next.set_fragment(None);
    next.set_scheme("https").ok()?;
    next.set_port(None).ok()?;
    Some(next)
}

/// Raster image MIME from magic bytes, or `None` for anything this client
/// will not serve mislabeled: embedded
/// declarations are often wrong, and a blob could be SVG or junk, so bytes
/// decide. Needs at least 12 bytes.
pub fn sniff_image_content_type(data: &[u8]) -> Option<&'static str> {
    if data.len() < 12 {
        return None;
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()) {
        return Some("image/webp");
    }
    None
}

/// Cover Art Archive client over the archive's executor. Built once with
/// the providers; every call names its priority.
#[derive(Debug, Clone)]
pub struct CaaClient {
    executor: Executor,
    base: Option<Url>,
}

impl CaaClient {
    /// The client sending through `executor` to the archive at `base_url`.
    #[must_use]
    pub fn new(executor: Executor, base_url: &str) -> Self {
        let base = Url::parse(base_url.trim())
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base());
        if base.is_none() {
            tracing::error!("the Cover Art Archive address is not an http or https URL");
        }
        Self { executor, base }
    }

    /// The executor every archive request goes through.
    #[must_use]
    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    /// Fetch the front cover of a release or release group at one size,
    /// the way v2 served covers: `/{entity}/{mbid}/front-{size}`, which the
    /// archive renders at 250, 500 and 1200 pixels, so nothing is resized
    /// here. `None` means the archive has no front cover (404 at the end of
    /// the redirects), which is authoritative. The original has
    /// [`ORIGINAL_DEADLINE`] to arrive.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for a malformed MBID (nothing is sent),
    /// [`ProviderError::Redirect`] for a hop off the archive hosts, a
    /// payload error for an image past `maximum_bytes` ([`PayloadKind::TooLarge`])
    /// or bytes that are not a raster image ([`PayloadKind::Contract`]),
    /// otherwise the archive's typed failure.
    pub async fn fetch_front(
        &self,
        entity: EntityKind,
        mbid: &str,
        size: DownloadSize,
        maximum_bytes: usize,
        priority: RequestPriority,
    ) -> Result<Option<ArtworkBytes>, ProviderError> {
        let normalized = normalize(mbid)?;
        let front = match size {
            DownloadSize::Full => "front".to_owned(),
            other => format!("front-{}", other.label()),
        };
        let request = Request::get(self.base()?, &[entity.path(), &normalized, &front], &[])
            .map_err(|_| invalid("the Cover Art Archive address cannot carry a path"))?;
        let request = match size {
            DownloadSize::Full => request.large_answer(
                maximum_bytes.min(TRANSPORT_MAX_BODY_BYTES),
                ORIGINAL_DEADLINE,
            ),
            _ => request.max_body(maximum_bytes),
        };
        let Some(reply) = self.send(request, priority).await? else {
            return Ok(None);
        };
        let content_type = sniff_image_content_type(reply.bytes())
            .ok_or_else(|| contract("the artwork is not a raster image"))?;
        Ok(Some(ArtworkBytes {
            bytes: reply.bytes().to_vec(),
            content_type: content_type.to_owned(),
        }))
    }

    /// List available artwork images for a release or release group from Cover
    /// Art Archive's JSON index (`/{entity}/{mbid}`). `Ok(None)` means the
    /// archive returned 404 (no artwork listed). Only called on demand at
    /// `UserInitiated` priority; never polled in the background.
    pub async fn list_images(
        &self,
        entity: EntityKind,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<Option<Vec<CaaImage>>, ProviderError> {
        let normalized = normalize(mbid)?;
        let request = Request::get(self.base()?, &[entity.path(), &normalized], &[])
            .map_err(|_| invalid("the Cover Art Archive address cannot carry a path"))?
            .max_body(MAX_INDEX_BODY_BYTES);
        let Some(reply) = self.send(request, priority).await? else {
            return Ok(None);
        };
        Ok(Some(parse_caa_images(reply.bytes())?))
    }

    /// Cached, singleflight-deduped [`Self::list_images`] backed by
    /// `metadata-cache.db` (24h fresh, 7d negative cache on 404; provider
    /// outages are never cached as missing).
    pub async fn list_images_cached(
        &self,
        cache: &ProviderCacheStore,
        entity: EntityKind,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<Vec<CaaImage>, ProviderError> {
        let normalized = normalize(mbid)?;
        let key = CacheKey::new(
            Source::CoverArtArchive,
            &["images", entity.path(), &normalized],
        );
        let client = self.clone();
        let found = cache
            .get_or_fetch(
                &key,
                Policy::COVER_ART_INDEX,
                priority,
                move |prio| async move {
                    match client.list_images(entity, &normalized, prio).await? {
                        Some(images) => Ok(Fetched::Found(images)),
                        None => Ok(Fetched::Missing),
                    }
                },
            )
            .await?;
        Ok(found.unwrap_or_default())
    }

    /// Fetch a specific Cover Art Archive image URL after validating it through
    /// [`check_redirect_hop`]. Rejects any URL off the archive hosts without
    /// sending a request.
    pub async fn fetch_image_url(
        &self,
        image_url: &str,
        maximum_bytes: usize,
        priority: RequestPriority,
    ) -> Result<Option<ArtworkBytes>, ProviderError> {
        let parsed =
            Url::parse(image_url.trim()).map_err(|_| invalid("image URL is not a valid URL"))?;
        let validated = check_redirect_hop(&parsed)
            .ok_or_else(|| invalid("image URL is not on Cover Art Archive"))?;
        let request = Request::get_url(validated).large_answer(
            maximum_bytes.min(TRANSPORT_MAX_BODY_BYTES),
            ORIGINAL_DEADLINE,
        );
        let Some(reply) = self.send(request, priority).await? else {
            return Ok(None);
        };
        let content_type = sniff_image_content_type(reply.bytes())
            .ok_or_else(|| contract("the artwork is not a raster image"))?;
        Ok(Some(ArtworkBytes {
            bytes: reply.bytes().to_vec(),
            content_type: content_type.to_owned(),
        }))
    }

    /// One request through the executor, following the archive's
    /// redirects. A 404 is `None`.
    async fn send(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Option<Reply>, ProviderError> {
        match self
            .executor
            .send(request.redirects(Redirects::Follow(&HOPS)), priority)
            .await
        {
            Ok(reply) => Ok(Some(reply)),
            Err(ProviderError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn base(&self) -> Result<&Url, ProviderError> {
        self.base
            .as_ref()
            .ok_or_else(|| invalid("the Cover Art Archive address is not usable"))
    }
}

/// A lowercase MBID, or the refusal to send a malformed one.
fn normalize(mbid: &str) -> Result<String, ProviderError> {
    let normalized = mbid.trim().to_ascii_lowercase();
    if is_valid_mbid(&normalized) {
        Ok(normalized)
    } else {
        Err(invalid("malformed MBID"))
    }
}

fn invalid(reason: &'static str) -> ProviderError {
    ProviderError::Invalid {
        provider: SOURCE,
        reason,
    }
}

fn contract(message: &str) -> ProviderError {
    ProviderError::Payload {
        provider: SOURCE,
        kind: PayloadKind::Contract,
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::executor::Method;
    use crate::test_support::{Scripted, ScriptedWire};
    use crate::{Providers, TransportKind};

    const MBID: &str = "aff0622e-7bd3-4fb6-9ca3-0fa19dd2340b";

    /// An original that is slow to arrive gets [`ORIGINAL_DEADLINE`]; a
    /// thumbnail keeps the spec's 30 seconds. The caller's size cap still
    /// holds for the original.
    #[tokio::test(start_paused = true)]
    async fn an_original_has_longer_to_arrive_than_a_thumbnail() {
        let wire = Arc::new(ScriptedWire::new());
        let base = "http://127.0.0.1:9/coverart";
        for front in ["front", "front-500"] {
            wire.on(
                Method::Get,
                &format!("{base}/release/{MBID}/{front}"),
                Scripted::Hang,
            );
        }
        wire.answer(
            &format!("{base}/release-group/{MBID}/front"),
            200,
            &[],
            vec![0xff; 65],
        );
        let providers = Providers::unpaced(wire);
        for (size, deadline) in [
            (DownloadSize::Size500, SPEC.timeout),
            (DownloadSize::Full, ORIGINAL_DEADLINE),
        ] {
            let started = tokio::time::Instant::now();
            let result = providers
                .coverart
                .fetch_front(
                    EntityKind::Release,
                    MBID,
                    size,
                    1 << 20,
                    RequestPriority::BackgroundSync,
                )
                .await;
            assert!(
                matches!(
                    result,
                    Err(ProviderError::Transport {
                        kind: TransportKind::Timeout,
                        ..
                    })
                ),
                "{size:?}: {result:?}"
            );
            assert_eq!(started.elapsed().as_secs(), deadline.as_secs(), "{size:?}");
        }
        let over_cap = providers
            .coverart
            .fetch_front(
                EntityKind::ReleaseGroup,
                MBID,
                DownloadSize::Full,
                64,
                RequestPriority::BackgroundSync,
            )
            .await;
        assert!(
            matches!(
                over_cap,
                Err(ProviderError::Payload {
                    kind: PayloadKind::TooLarge,
                    ..
                })
            ),
            "{over_cap:?}"
        );
    }

    #[test]
    fn redirect_hops_stay_on_the_archive_hosts() {
        let current = Url::parse("https://coverartarchive.org/release/x/front-500").unwrap();
        let hop = |location: &str| {
            current
                .join(location)
                .ok()
                .and_then(|next| check_redirect_hop(&next))
                .map(String::from)
        };
        assert_eq!(
            hop("http://archive.org/download/a/b.jpg#frag").as_deref(),
            Some("https://archive.org/download/a/b.jpg")
        );
        assert_eq!(
            hop("https://ia800.us.archive.org:443/x.png?y=1").as_deref(),
            Some("https://ia800.us.archive.org/x.png?y=1")
        );
        assert_eq!(
            hop("/release/x/1-500.jpg").as_deref(),
            Some("https://coverartarchive.org/release/x/1-500.jpg")
        );
        for bad in [
            "https://evil.com#.archive.org/x",
            "https://evil.com?.archive.org/x",
            "https://evil.com\\.archive.org/x",
            "https://archive.org@evil.com/x",
            "https://user:pw@archive.org/x",
            "https://archive.org.evil.com/x",
            "https://archive.org:8443/x",
            "ftp://archive.org/x",
            "https://127.0.0.1/x",
            "https://[::1]/x",
            "//evil.com/x",
        ] {
            assert!(hop(bad).is_none(), "{bad} must be refused");
        }
    }

    #[tokio::test]
    async fn list_images_parses_int_and_string_ids_upgrades_https_and_caches_404() {
        let wire = Arc::new(ScriptedWire::new());
        let base = "http://127.0.0.1:9/coverart";
        let payload = serde_json::json!({
            "images": [
                {
                    "id": "200",
                    "front": false,
                    "back": true,
                    "types": ["Back"],
                    "comment": "Back cover",
                    "image": "http://coverartarchive.org/release/x/200.jpg",
                    "thumbnails": {
                        "500": "http://ia800.us.archive.org/200-500.jpg"
                    }
                },
                {
                    "id": 100,
                    "front": true,
                    "back": false,
                    "types": ["Front"],
                    "comment": "",
                    "image": "http://archive.org/download/x/100.png",
                    "thumbnails": {
                        "500": "https://evil.example/hijack.jpg",
                        "small": "http://coverartarchive.org/release/x/100-250.jpg"
                    }
                },
                {
                    "id": "999",
                    "front": true,
                    "back": false,
                    "types": ["Front"],
                    "comment": "Bad host",
                    "image": "https://evil.example/cover.jpg",
                    "thumbnails": {}
                }
            ]
        });
        wire.answer(
            &format!("{base}/release/{MBID}"),
            200,
            &[("content-type", "application/json")],
            serde_json::to_vec(&payload).unwrap(),
        );
        wire.answer(
            &format!("{base}/release-group/{MBID}"),
            404,
            &[],
            Vec::new(),
        );

        let providers = Providers::unpaced(wire.clone());
        let images = providers
            .coverart
            .list_images_cached(
                &providers.cache,
                EntityKind::Release,
                MBID,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(images.len(), 2, "evil host entry must be dropped");
        assert_eq!(images[0].id, "100", "front image sorted first");
        assert_eq!(
            images[0].image_url,
            "https://archive.org/download/x/100.png"
        );
        assert_eq!(
            images[0].thumbnail_url, "https://coverartarchive.org/release/x/100-250.jpg",
            "evil 500 thumbnail skipped in favor of safe small thumbnail"
        );
        assert_eq!(images[1].id, "200");
        assert_eq!(
            images[1].thumbnail_url,
            "https://ia800.us.archive.org/200-500.jpg"
        );

        // Second call serves from cache without hitting the wire again.
        let calls_after_first = wire.sent().len();
        let cached = providers
            .coverart
            .list_images_cached(
                &providers.cache,
                EntityKind::Release,
                MBID,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(cached, images);
        assert_eq!(wire.sent().len(), calls_after_first);

        // 404 is negatively cached.
        let missing = providers
            .coverart
            .list_images_cached(
                &providers.cache,
                EntityKind::ReleaseGroup,
                MBID,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert!(missing.is_empty());
        let calls_after_miss = wire.sent().len();
        let missing_again = providers
            .coverart
            .list_images_cached(
                &providers.cache,
                EntityKind::ReleaseGroup,
                MBID,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert!(missing_again.is_empty());
        assert_eq!(wire.sent().len(), calls_after_miss);

        // fetch_image_url rejects non-archive URLs before touching the wire.
        let rejected = providers
            .coverart
            .fetch_image_url(
                "https://evil.example/cover.jpg",
                1024,
                RequestPriority::UserInitiated,
            )
            .await;
        assert!(matches!(rejected, Err(ProviderError::Invalid { .. })));
    }
}
