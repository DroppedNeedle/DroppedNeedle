//! Soundiiz's Playlist Import API: a list of songs in, a temporary import
//! link out. A share page's visitor opens the link to save the list to
//! their own music service; Soundiiz does the sign-in there and the
//! matching. No key and no account are needed to make a link, which lasts
//! 24 hours (support.soundiiz.com/hc/articles/36613501259922, read
//! 2026-12-19).
//!
//! Anyone holding a link may open it again until it expires, so one link
//! serves every visitor of a share: [`SoundiizClient::import_link`] keeps
//! up to [`MAX_KEPT_LINKS`] ephemeral links in RAM (never in
//! `ProviderCacheStore`, so expired remote links are never served from
//! disk) until an hour before they expire, using a short sync lock and
//! cancellation-safe [`Singleflight`] so concurrent presses share one
//! call without blocking cache hits for other shares. The link Soundiiz
//! answers is followed only when it sits under the import address itself.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::RequestPriority;
use crate::client::{decode, parse_base, payload, unusable_base};
use crate::error::{MAX_RETRY_AFTER, PayloadKind, ProviderError};
use crate::executor::{Backoff, Executor, Request, Spec, Url, standard_classify};
use crate::singleflight::Singleflight;

/// The import endpoint the client sends to.
pub const IMPORT_URL: &str = "https://soundiiz.com/go/import-playlist";
/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "soundiiz";
/// Most songs one link holds, as Soundiiz documents.
pub const MAX_SONGS: usize = 200;
/// Largest answer read: a few short fields.
const MAX_BODY_BYTES: usize = 16 * 1024;
/// A kept link is handed out only while this long is left on it, so the
/// visitor has time to sign in and transfer.
const KEEP_LEFT_SECS: i64 = 3_600;
/// Longest lifetime trusted from an upstream answer (Soundiiz documents 24h).
const MAX_KEEP_SECS: i64 = 86_400;
/// Most ephemeral import links kept in memory at once.
const MAX_KEPT_LINKS: usize = 512;
/// Longest import link id segment accepted under the import path.
const MAX_LINK_ID_LEN: usize = 128;

/// Soundiiz on the wire: the standard rules, and a 429 that names no wait
/// rests a minute (its documented window).
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(60)),
    retry_after_cap: MAX_RETRY_AFTER,
    classify: standard_classify,
};

/// The service an import link opens on. With none, the visitor picks on
/// Soundiiz's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Spotify,
    AppleMusic,
    YouTubeMusic,
}

impl Destination {
    /// Soundiiz's name for it, which this API takes.
    #[must_use]
    pub const fn corename(self) -> &'static str {
        match self {
            Self::Spotify => "spotify",
            Self::AppleMusic => "applemusicapp",
            Self::YouTubeMusic => "ytmusic",
        }
    }

    /// The destination Soundiiz names `corename`.
    #[must_use]
    pub fn from_corename(corename: &str) -> Option<Self> {
        [Self::Spotify, Self::AppleMusic, Self::YouTubeMusic]
            .into_iter()
            .find(|destination| destination.corename() == corename)
    }
}

/// One song of an import: Soundiiz matches it by title and artists, and
/// takes its album and ISRC too.
#[derive(Debug, Clone, Serialize)]
pub struct ImportSong<'a> {
    pub title: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub artists: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isrc: Option<&'a str>,
}

/// The request body (wire shape verified 2026-12-19).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportRequest<'a> {
    title: &'a str,
    source_name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<&'static str>,
    tracklist: &'a [ImportSong<'a>],
}

/// The answer (wire shape verified 2026-12-19). `expiresAt` is unix
/// seconds.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportAnswer {
    share_url: String,
    expires_at: i64,
}

/// One kept link and when Soundiiz drops it (unix seconds).
#[derive(Debug, Clone)]
struct KeptLink {
    url: Url,
    expires_at: i64,
}

impl KeptLink {
    fn is_fresh(&self, now_unix: i64) -> bool {
        self.expires_at.saturating_sub(KEEP_LEFT_SECS) > now_unix
    }
}

/// Soundiiz import links. Built once with the providers; cheap to clone,
/// and clones share the kept links and in-flight coalescer.
#[derive(Debug, Clone)]
pub struct SoundiizClient {
    executor: Executor,
    import_url: Option<Url>,
    kept: Arc<Mutex<HashMap<String, KeptLink>>>,
    flights: Singleflight<Url>,
}

impl SoundiizClient {
    /// The client sending through `executor` to the import endpoint at
    /// `import_url`.
    #[must_use]
    pub fn new(executor: Executor, import_url: &str) -> Self {
        Self {
            executor,
            import_url: parse_base(import_url, SOURCE),
            kept: Arc::default(),
            flights: Singleflight::new(),
        }
    }

    /// A kept import link for `key` while it still has an hour left at
    /// `now_unix`, without touching the network.
    #[must_use]
    pub fn cached_link(&self, key: &str, now_unix: i64) -> Option<Url> {
        let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        kept.get(key)
            .filter(|link| link.is_fresh(now_unix))
            .map(|link| link.url.clone())
    }

    /// An import link for `songs` (the first [`MAX_SONGS`]) as a playlist
    /// named `title`, opening on `destination`. The link kept under `key`
    /// is answered while it has an hour left at `now_unix`; otherwise one
    /// coalesced call makes a new one.
    ///
    /// # Errors
    ///
    /// The typed failure of the call, of its answer, or a link that is not
    /// under the import address.
    pub async fn import_link(
        &self,
        key: &str,
        now_unix: i64,
        title: &str,
        destination: Option<Destination>,
        songs: &[ImportSong<'_>],
        priority: RequestPriority,
    ) -> Result<Url, ProviderError> {
        if let Some(url) = self.cached_link(key, now_unix) {
            return Ok(url);
        }
        let base = self
            .import_url
            .clone()
            .ok_or_else(|| unusable_base(SOURCE))?;
        let body = serde_json::to_vec(&ImportRequest {
            title,
            source_name: "DroppedNeedle",
            destination: destination.map(Destination::corename),
            tracklist: &songs[..songs.len().min(MAX_SONGS)],
        })
        .map_err(|_| unusable_base(SOURCE))?;
        let executor = self.executor.clone();
        let kept = Arc::clone(&self.kept);
        let cache_key = key.to_owned();
        self.flights
            .run(key, move || async move {
                {
                    let map = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(link) = map.get(&cache_key).filter(|link| link.is_fresh(now_unix)) {
                        return Ok(link.url.clone());
                    }
                }
                let request =
                    Request::post_json(&base, &[], body).map_err(|_| unusable_base(SOURCE))?;
                let reply = executor.send(request, priority).await?;
                let answer: ImportAnswer = decode(&reply)?;
                let url = own_link(&base, &answer.share_url).ok_or_else(|| {
                    payload(
                        SOURCE,
                        PayloadKind::Contract,
                        "the import link is not under the import address",
                    )
                })?;
                let expires_at = answer
                    .expires_at
                    .min(now_unix.saturating_add(MAX_KEEP_SECS));
                let entry = KeptLink {
                    url: url.clone(),
                    expires_at,
                };
                {
                    let mut map = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    map.retain(|_, link| link.is_fresh(now_unix));
                    if entry.is_fresh(now_unix) {
                        if !map.contains_key(&cache_key) && map.len() >= MAX_KEPT_LINKS {
                            if let Some(evict) = map
                                .iter()
                                .min_by_key(|(_, link)| link.expires_at)
                                .map(|(oldest, _)| oldest.clone())
                            {
                                map.remove(&evict);
                            }
                        }
                        map.insert(cache_key, entry);
                    }
                }
                Ok(url)
            })
            .await
            .map(|url| (*url).clone())
            .map_err(|err| (*err).clone())
    }
}

/// `raw` when it is one import link under `base`: the same scheme, host and
/// port, one more path segment of 1-[`MAX_LINK_ID_LEN`] letters and digits,
/// and nothing else, so a share page never sends a visitor anywhere
/// Soundiiz's answer names.
fn own_link(base: &Url, raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let id = url
        .path()
        .strip_prefix(base.path().trim_end_matches('/'))?
        .strip_prefix('/')?;
    let own = url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && !id.is_empty()
        && id.len() <= MAX_LINK_ID_LEN
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric());
    own.then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Providers;
    use crate::executor::{Body, Method};
    use crate::test_support::{Scripted, ScriptedWire};

    const BASE: &str = "http://127.0.0.1:9/soundiiz";
    const NOW: i64 = 1_800_000_000;

    fn made(link: &str) -> Scripted {
        Scripted::Answer {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: format!(
                r#"{{"status":"success","nbTracks":200,"shareUrl":"{link}","expiresAt":{}}}"#,
                NOW + 86_400
            )
            .into_bytes(),
        }
    }

    /// A list goes as its first 200 songs; its link is answered again with
    /// no call until it has an hour left, and a link anywhere else is
    /// refused and kept for nobody.
    #[tokio::test]
    async fn one_link_serves_a_share_until_an_hour_before_it_expires() {
        let wire = Arc::new(ScriptedWire::new());
        for link in [
            format!("{BASE}/first"),
            format!("{BASE}/second"),
            "https://evil.example/go/import-playlist/x".to_owned(),
        ] {
            wire.on(Method::Post, BASE, made(&link));
        }
        let providers = Providers::unpaced(wire.clone());
        let titles: Vec<String> = (0..250).map(|n| format!("Song {n}")).collect();
        let songs: Vec<ImportSong<'_>> = titles
            .iter()
            .map(|title| ImportSong {
                title,
                artists: "Artist",
                album: None,
                isrc: Some("USAAA2600001"),
            })
            .collect();
        let link = |now: i64, key: &'static str| {
            let soundiiz = providers.soundiiz.clone();
            let songs = songs.clone();
            async move {
                soundiiz
                    .import_link(
                        key,
                        now,
                        "Mix",
                        Some(Destination::Spotify),
                        &songs,
                        RequestPriority::UserInitiated,
                    )
                    .await
            }
        };
        assert_eq!(
            link(NOW, "7:spotify").await.unwrap().as_str(),
            format!("{BASE}/first")
        );
        let sent = wire.sent();
        let Body::Json(body) = &sent[0].body else {
            panic!("a JSON body");
        };
        let body: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(body["title"], "Mix");
        assert_eq!(body["sourceName"], "DroppedNeedle");
        assert_eq!(body["destination"], "spotify");
        assert_eq!(body["tracklist"].as_array().unwrap().len(), MAX_SONGS);
        assert_eq!(
            body["tracklist"][0],
            serde_json::json!({"title": "Song 0", "artists": "Artist", "isrc": "USAAA2600001"})
        );

        let last_kept = NOW + 86_400 - KEEP_LEFT_SECS - 1;
        assert_eq!(
            providers
                .soundiiz
                .cached_link("7:spotify", last_kept)
                .map(String::from)
                .as_deref(),
            Some(format!("{BASE}/first").as_str())
        );
        assert_eq!(
            link(last_kept, "7:spotify").await.unwrap().as_str(),
            format!("{BASE}/first")
        );
        assert_eq!(wire.sent().len(), 1, "a kept link makes no call");
        let due = NOW + 86_400 - KEEP_LEFT_SECS;
        assert_eq!(providers.soundiiz.cached_link("7:spotify", due), None);
        assert_eq!(
            link(due, "7:spotify").await.unwrap().as_str(),
            format!("{BASE}/second")
        );

        assert!(
            link(NOW, "8:spotify").await.is_err(),
            "a link off the import address"
        );
        assert!(
            link(NOW, "8:spotify").await.is_err(),
            "and nothing kept for it"
        );
        assert_eq!(wire.sent().len(), 4);
    }

    #[test]
    fn only_an_import_link_under_the_import_address_is_followed() {
        let base = Url::parse(IMPORT_URL).unwrap();
        let link = "https://soundiiz.com/go/import-playlist/659a106fc3868b094bf2ae94b5673411";
        assert_eq!(
            own_link(&base, link).map(String::from).as_deref(),
            Some(link)
        );
        let max_id = format!(
            "https://soundiiz.com/go/import-playlist/{}",
            "a".repeat(128)
        );
        assert_eq!(
            own_link(&base, &max_id).map(String::from).as_deref(),
            Some(max_id.as_str())
        );
        let over_id = format!(
            "https://soundiiz.com/go/import-playlist/{}",
            "a".repeat(129)
        );
        for refused in [
            "http://soundiiz.com/go/import-playlist/abc123",
            "https://soundiiz.com.evil.example/go/import-playlist/abc123",
            "https://evil.example/go/import-playlist/abc123",
            "https://soundiiz.com:8443/go/import-playlist/abc123",
            "https://user@soundiiz.com/go/import-playlist/abc123",
            "https://soundiiz.com/go/import-playlist/",
            "https://soundiiz.com/go/import-playlist",
            "https://soundiiz.com/go/import-playlistx/abc123",
            "https://soundiiz.com/go/import-playlist/abc/def",
            "https://soundiiz.com/go/import-playlist/%2F%2Fevil.example",
            "https://soundiiz.com/go/import-playlist/abc123?next=https://evil.example",
            "https://soundiiz.com/go/import-playlist/abc123#x",
            "javascript:alert(1)",
            over_id.as_str(),
        ] {
            assert_eq!(own_link(&base, refused), None, "{refused}");
        }
    }

    fn made_expiring(link: &str, expires_at: i64) -> Scripted {
        Scripted::Answer {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: format!(
                r#"{{"status":"success","nbTracks":1,"shareUrl":"{link}","expiresAt":{expires_at}}}"#
            )
            .into_bytes(),
        }
    }

    #[tokio::test]
    async fn cache_clamps_expiry_survives_underflow_and_evicts_soonest_over_cap() {
        let wire = Arc::new(ScriptedWire::new());
        // 1. i64::MIN expiresAt must not underflow/panic, and must not be cached.
        wire.on(
            Method::Post,
            BASE,
            made_expiring(&format!("{BASE}/min1"), i64::MIN),
        );
        wire.on(
            Method::Post,
            BASE,
            made_expiring(&format!("{BASE}/min2"), i64::MIN),
        );
        // 2. Far-future expiresAt (10 days) must be clamped to now + 24h.
        wire.on(
            Method::Post,
            BASE,
            made_expiring(&format!("{BASE}/far1"), NOW + 10 * 86_400),
        );
        wire.on(
            Method::Post,
            BASE,
            made_expiring(&format!("{BASE}/far2"), NOW + 2 * 86_400),
        );
        let providers = Providers::unpaced(wire.clone());
        let song = [ImportSong {
            title: "Song",
            artists: "Artist",
            album: None,
            isrc: None,
        }];
        let first_min = providers
            .soundiiz
            .import_link(
                "min",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(first_min.as_str(), format!("{BASE}/min1"));
        let second_min = providers
            .soundiiz
            .import_link(
                "min",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(
            second_min.as_str(),
            format!("{BASE}/min2"),
            "already-expiring link must not be kept"
        );

        let far1 = providers
            .soundiiz
            .import_link(
                "far",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(far1.as_str(), format!("{BASE}/far1"));
        // At NOW + 86_400 - KEEP_LEFT_SECS, a clamped 24h entry has expired.
        let far2 = providers
            .soundiiz
            .import_link(
                "far",
                NOW + 86_400 - KEEP_LEFT_SECS,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(
            far2.as_str(),
            format!("{BASE}/far2"),
            "far-future expiresAt must be clamped to 24h"
        );

        // 3. Fill 512 entries with varying expiries, then add a 513th: the
        // soonest-expiring entry ("k0") must be evicted, while a later one stays cached.
        let cap_wire = Arc::new(ScriptedWire::new());
        for i in 0..513usize {
            cap_wire.on(
                Method::Post,
                BASE,
                made_expiring(
                    &format!("{BASE}/link{i}"),
                    NOW + KEEP_LEFT_SECS + 100 + i as i64,
                ),
            );
        }
        cap_wire.on(
            Method::Post,
            BASE,
            made_expiring(&format!("{BASE}/refetched0"), NOW + 86_400),
        );
        let cap_providers = Providers::unpaced(cap_wire.clone());
        for i in 0..513usize {
            let key = format!("k{i}");
            let got = cap_providers
                .soundiiz
                .import_link(
                    &key,
                    NOW,
                    "Mix",
                    None,
                    &song,
                    RequestPriority::UserInitiated,
                )
                .await
                .unwrap();
            assert_eq!(got.as_str(), format!("{BASE}/link{i}"));
        }
        assert_eq!(cap_wire.sent().len(), 513);
        // k512 is still cached (0 new wire calls).
        let hit = cap_providers
            .soundiiz
            .import_link(
                "k512",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(hit.as_str(), format!("{BASE}/link512"));
        assert_eq!(cap_wire.sent().len(), 513);
        // k0 had the earliest expires_at and must have been evicted (triggers wire call 514).
        let evicted = cap_providers
            .soundiiz
            .import_link(
                "k0",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(evicted.as_str(), format!("{BASE}/refetched0"));
        assert_eq!(cap_wire.sent().len(), 514);
    }

    #[tokio::test]
    async fn singleflight_coalesces_concurrent_calls_and_caches_even_if_caller_cancels() {
        use crate::executor::{Prepared, Wire, WireAnswer, WireError};
        use futures_util::future::BoxFuture;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;

        struct GatedWire {
            calls: AtomicUsize,
            entered: Notify,
            release: Notify,
            finished: Notify,
        }

        impl Wire for GatedWire {
            fn send<'a>(
                &'a self,
                _prepared: Prepared<'a>,
            ) -> BoxFuture<'a, Result<WireAnswer, WireError>> {
                Box::pin(async move {
                    let n = self.calls.fetch_add(1, Ordering::SeqCst);
                    self.entered.notify_waiters();
                    self.release.notified().await;
                    self.finished.notify_waiters();
                    Ok(WireAnswer {
                        status: 200,
                        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                        body: format!(
                            r#"{{"status":"success","nbTracks":1,"shareUrl":"{BASE}/shared{n}","expiresAt":{}}}"#,
                            NOW + 86_400
                        )
                        .into_bytes(),
                        peer_public: Some(true),
                    })
                })
            }
        }

        let wire = Arc::new(GatedWire {
            calls: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Notify::new(),
            finished: Notify::new(),
        });
        let providers = Providers::unpaced(wire.clone());
        let song = [ImportSong {
            title: "Song",
            artists: "Artist",
            album: None,
            isrc: None,
        }];

        // Pre-warm another key? Instead test caller cancellation + concurrent coalescing:
        // Start caller 1 on "cancel-key", wait for wire entry, cancel caller 1, release wire,
        // then confirm a subsequent caller gets the cached link without a second wire call.
        let c1 = providers.soundiiz.clone();
        let entered = wire.entered.notified();
        tokio::pin!(entered);
        entered.as_mut().enable();
        let task1 = tokio::spawn(async move {
            let song = [ImportSong {
                title: "Song",
                artists: "Artist",
                album: None,
                isrc: None,
            }];
            c1.import_link(
                "cancel-key",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .expect("flight entered wire");
        // Drop/abort caller 1 mid-flight.
        task1.abort();
        let _ = task1.await;

        let finished = wire.finished.notified();
        tokio::pin!(finished);
        finished.as_mut().enable();
        wire.release.notify_waiters();
        tokio::time::timeout(Duration::from_secs(5), finished)
            .await
            .expect("background flight finished");
        // Yield so the background singleflight task stores the link before the next call.
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }

        // Now ask for "cancel-key" again: with Singleflight caching inside the flight,
        // it must hit cache immediately with 0 additional wire calls!
        let cached = tokio::time::timeout(
            Duration::from_secs(2),
            providers.soundiiz.import_link(
                "cancel-key",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            ),
        )
        .await
        .expect("cached call must not hang waiting for wire")
        .unwrap();
        assert_eq!(cached.as_str(), format!("{BASE}/shared0"));
        assert_eq!(wire.calls.load(Ordering::SeqCst), 1);

        // Now verify two concurrent callers on "shared-key" coalesce to 1 wire call
        // AND while "shared-key" is in flight, a cached lookup on "cancel-key" is NOT blocked.
        let entered2 = wire.entered.notified();
        tokio::pin!(entered2);
        entered2.as_mut().enable();
        let a = {
            let client = providers.soundiiz.clone();
            tokio::spawn(async move {
                let song = [ImportSong {
                    title: "Song",
                    artists: "Artist",
                    album: None,
                    isrc: None,
                }];
                client
                    .import_link(
                        "shared-key",
                        NOW,
                        "Mix",
                        None,
                        &song,
                        RequestPriority::UserInitiated,
                    )
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), entered2)
            .await
            .expect("second flight entered wire");
        let b = {
            let client = providers.soundiiz.clone();
            tokio::spawn(async move {
                let song = [ImportSong {
                    title: "Song",
                    artists: "Artist",
                    album: None,
                    isrc: None,
                }];
                client
                    .import_link(
                        "shared-key",
                        NOW,
                        "Mix",
                        None,
                        &song,
                        RequestPriority::UserInitiated,
                    )
                    .await
            })
        };
        // Cache hit on another key must complete immediately while "shared-key" is blocked!
        let other_hit = tokio::time::timeout(
            Duration::from_secs(2),
            providers.soundiiz.import_link(
                "cancel-key",
                NOW,
                "Mix",
                None,
                &song,
                RequestPriority::UserInitiated,
            ),
        )
        .await
        .expect("unrelated cache hit must not block behind in-flight request")
        .unwrap();
        assert_eq!(other_hit.as_str(), format!("{BASE}/shared0"));

        wire.release.notify_waiters();
        let (ra, rb) = tokio::join!(a, b);
        assert_eq!(ra.unwrap().unwrap().as_str(), format!("{BASE}/shared1"));
        assert_eq!(rb.unwrap().unwrap().as_str(), format!("{BASE}/shared1"));
        assert_eq!(wire.calls.load(Ordering::SeqCst), 2);
    }
}
