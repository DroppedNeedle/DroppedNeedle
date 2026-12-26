//! Soundiiz's Playlist Import API: a list of songs in, a temporary import
//! link out. A share page's visitor opens the link to save the list to
//! their own music service; Soundiiz does the sign-in there and the
//! matching. No key and no account are needed to make a link, which lasts
//! 24 hours (support.soundiiz.com/hc/articles/36613501259922, read
//! 2026-12-19).
//!
//! Anyone holding a link may open it again until it expires, so one link
//! serves every visitor of a share: [`SoundiizClient::import_link`] keeps
//! each under its caller's key until an hour before it expires, holding
//! the memo across the check and the call so presses at once make one
//! call. The link Soundiiz answers is followed only when it sits under the
//! import address itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::RequestPriority;
use crate::client::{decode, parse_base, payload, unusable_base};
use crate::error::{MAX_RETRY_AFTER, PayloadKind, ProviderError};
use crate::executor::{Backoff, Executor, Request, Spec, Url, standard_classify};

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

/// Soundiiz import links. Built once with the providers; cheap to clone,
/// and clones share the kept links.
#[derive(Debug, Clone)]
pub struct SoundiizClient {
    executor: Executor,
    import_url: Option<Url>,
    kept: Arc<Mutex<HashMap<String, KeptLink>>>,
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
        }
    }

    /// An import link for `songs` (the first [`MAX_SONGS`]) as a playlist
    /// named `title`, opening on `destination`. The link kept under `key`
    /// is answered while it has an hour left at `now_unix`; otherwise one
    /// call makes a new one.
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
        let mut kept = self.kept.lock().await;
        kept.retain(|_, link| link.expires_at - KEEP_LEFT_SECS > now_unix);
        if let Some(link) = kept.get(key) {
            return Ok(link.url.clone());
        }
        let base = self
            .import_url
            .as_ref()
            .ok_or_else(|| unusable_base(SOURCE))?;
        let body = serde_json::to_vec(&ImportRequest {
            title,
            source_name: "DroppedNeedle",
            destination: destination.map(Destination::corename),
            tracklist: &songs[..songs.len().min(MAX_SONGS)],
        })
        .map_err(|_| unusable_base(SOURCE))?;
        let request = Request::post_json(base, &[], body).map_err(|_| unusable_base(SOURCE))?;
        let reply = self.executor.send(request, priority).await?;
        let answer: ImportAnswer = decode(&reply)?;
        let url = own_link(base, &answer.share_url).ok_or_else(|| {
            payload(
                SOURCE,
                PayloadKind::Contract,
                "the import link is not under the import address",
            )
        })?;
        kept.insert(
            key.to_owned(),
            KeptLink {
                url: url.clone(),
                expires_at: answer.expires_at,
            },
        );
        Ok(url)
    }
}

/// `raw` when it is one import link under `base`: the same scheme, host and
/// port, one more path segment of letters and digits, and nothing else, so
/// a share page never sends a visitor anywhere Soundiiz's answer names.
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
            link(last_kept, "7:spotify").await.unwrap().as_str(),
            format!("{BASE}/first")
        );
        assert_eq!(wire.sent().len(), 1, "a kept link makes no call");
        let due = NOW + 86_400 - KEEP_LEFT_SECS;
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
        ] {
            assert_eq!(own_link(&base, refused), None, "{refused}");
        }
    }
}
