//! Plex source adapter.
//!
//! Live-version-cited quirks, kept with their citations:
//!
//! - Auth rides `X-Plex-Token` plus `X-Plex-Product`/`X-Plex-Version` and,
//!   when known, `X-Plex-Client-Identifier`, with `Accept: application/json`.
//! - An http base behind a TLS-terminating proxy answers with a 302 to
//!   https; when a redirect swapped only the scheme on the same host, port,
//!   and path, the adapter rewrites its stored base once so later calls go
//!   straight to https.
//! - Every payload unwraps the `MediaContainer` envelope; library browse
//!   pages through `X-Plex-Container-Start`/`X-Plex-Container-Size` and
//!   reads totals from `totalSize`. Music sections are `type == "artist"`.
//! - Decade filters spell `"2020s"`: the trailing `s` strips and the year
//!   expands to a comma-separated `2020..=2029` list.
//! - Playlist art prefers the playlist's own `composite` path and falls
//!   back to `/playlists/{id}/composite` when empty.
//! - Plex.tv account calls belong to the providers crate's plex.tv client,
//!   not this adapter. [`PlexTokenProbe`] reads `/resources` through it for
//!   links saved without a server token, per the Plex API 1.2.2 resource
//!   contract verified 2026-07-17: an account token authorizes
//!   `plex.tv/api/v2/resources`, and each server resource's `accessToken`
//!   is used for requests to that server.
//!
//! Payloads decode into the typed shapes in [`super::plex_models`]; a row
//! a view needs without its `ratingKey` is an upstream error.

mod catalog;
mod playlists_playback;

pub use self::playlists_playback::{ConfiguredPlexServer, PlexTokenProbe};

use std::sync::{Arc, RwLock};

use droppedneedle_kernel::clock::{Clock, SystemClock};
use droppedneedle_providers::CacheKey;

use super::models::{AlbumView, ArtistView, HubView, SourceName, StatsView, TrackView};
use super::plex_models::{Container, Envelope, Metadata};
use super::shared::{TtlCache, params};
use super::source::{AdapterError, AlbumBrowse, RemotePage};
use super::transport::{RemoteHttp, request_id};

/// How long discovered Plex music section ids are reused in memory.
pub const SECTION_CACHE_TTL_MS: i64 = 60_000;

/// Cache key for discovered Plex music sections: lowercased base URL and
/// a hash tag of the caller's token.
type SectionCacheKey = (String, String);

/// In-memory 60s cache of discovered Plex music section ids, mirroring
/// [`super::folders::FolderListCache`].
pub struct PlexSectionCache {
    cache: TtlCache<SectionCacheKey, Vec<String>>,
}

impl Default for PlexSectionCache {
    fn default() -> Self {
        Self {
            cache: TtlCache::new(SECTION_CACHE_TTL_MS),
        }
    }
}

impl PlexSectionCache {
    /// Cached music section ids for `key` while fresh at `now_ms`.
    pub fn get(&self, key: &SectionCacheKey, now_ms: i64) -> Option<Vec<String>> {
        self.cache.get(key, now_ms)
    }

    /// Store freshly discovered section ids, dropping stale entries.
    pub fn put(&self, key: SectionCacheKey, now_ms: i64, sections: Vec<String>) {
        self.cache.put(key, now_ms, sections);
    }
}

/// Plex browse client. Section ids pin the music libraries; when empty the
/// adapter resolves every `artist`-typed section.
pub struct PlexAdapter {
    pub(super) http: RemoteHttp,
    base_url: RwLock<String>,
    token: String,
    client_id: String,
    section_ids: Vec<String>,
    section_cache: Arc<PlexSectionCache>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for PlexAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexAdapter")
            .field("client_id", &self.client_id)
            .field("section_ids", &self.section_ids)
            .finish_non_exhaustive()
    }
}

impl PlexAdapter {
    /// Build a client for one server. Empty URL or token reads as
    /// unconfigured. `section_ids` pins music libraries; empty auto-resolves.
    /// Kept for the adapter tests; the app builds clients through
    /// [`ConnectionResolver::client`](super::connections::ConnectionResolver::client).
    pub fn new(
        client: reqwest::Client,
        base_url: String,
        token: String,
        client_id: String,
        section_ids: Vec<String>,
    ) -> Self {
        Self::over(
            RemoteHttp::new(client, SourceName::Plex, None),
            base_url,
            token,
            client_id,
            section_ids,
            Arc::default(),
            Arc::new(SystemClock),
        )
    }

    /// The same, over a configured HTTP layer and shared section cache.
    pub(crate) fn over(
        http: RemoteHttp,
        base_url: String,
        token: String,
        client_id: String,
        section_ids: Vec<String>,
        section_cache: Arc<PlexSectionCache>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            http,
            base_url: RwLock::new(base_url.trim_end_matches('/').to_owned()),
            token,
            client_id,
            section_ids,
            section_cache,
            clock,
        }
    }

    /// True when a base URL and token are present.
    pub fn is_configured(&self) -> bool {
        !self.base_url().is_empty() && !self.token.is_empty()
    }

    /// The address a path on this server is sent to.
    pub(super) fn url(&self, path: &str) -> Result<reqwest::Url, AdapterError> {
        RemoteHttp::url(&self.base_url(), path)
    }

    /// Current base URL; an https upgrade rewrites it in place.
    fn base_url(&self) -> String {
        self.base_url
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Connectivity probe against `/`. Returns the friendly-name label.
    pub async fn validate_connection(&self) -> Result<String, AdapterError> {
        let container = self.request("/", &[]).await?;
        Ok(format!(
            "Connected to {} (v{})",
            container.friendly_name.as_deref().unwrap_or("Unknown"),
            container.version.as_deref().unwrap_or("unknown")
        ))
    }

    /// The server's machine id (`/identity`); `None` when the server does
    /// not name one or answers with an error.
    pub async fn machine_identifier(&self) -> Result<Option<String>, AdapterError> {
        match self.request("/identity", &[]).await {
            Ok(container) => Ok(non_empty(container.machine_identifier.as_deref())),
            Err(AdapterError::Api(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Music library sections (`type == "artist"`).
    pub async fn music_libraries(&self) -> Result<Vec<(String, String)>, AdapterError> {
        self.require_configured()?;
        let container = self.request("/library/sections", &[]).await?;
        Ok(container
            .directory
            .into_iter()
            .filter(|section| section.kind.as_deref() == Some("artist"))
            .filter_map(|section| Some((section.key?, section.title.unwrap_or_default())))
            .collect())
    }

    /// Hub highlights. Sections fail open to empty; an all-failed hub is an
    /// upstream error.
    pub async fn hub(&self) -> Result<HubView, AdapterError> {
        self.require_configured()?;
        let sections = match self.resolve_sections().await {
            Ok(sections) => sections,
            Err(_) => {
                return Err(AdapterError::Api(
                    "All Plex hub data requests failed".to_owned(),
                ));
            }
        };
        let preview_browse = AlbumBrowse {
            limit: 12,
            ..AlbumBrowse::default()
        };
        let (stats, recent, added, preview, genres) = tokio::join!(
            self.stats_in(&sections),
            self.recent_in(&sections, 20),
            self.recently_added_in(&sections, 20),
            self.albums_in(&sections, &preview_browse),
            self.taxonomy_in(&sections, "genre"),
        );
        let failures = [
            stats.is_err(),
            recent.is_err(),
            added.is_err(),
            preview.is_err(),
            genres.is_err(),
        ]
        .into_iter()
        .filter(|failed| *failed)
        .count();
        if failures == 5 {
            return Err(AdapterError::Api(
                "All Plex hub data requests failed".to_owned(),
            ));
        }
        Ok(HubView {
            source: SourceName::Plex,
            stats: stats.ok(),
            recently_played: recent.unwrap_or_default(),
            recently_added: added.unwrap_or_default(),
            favorites: Vec::new(),
            favorite_artists: Vec::new(),
            most_played_artists: Vec::new(),
            all_albums_preview: preview.map(|page| page.items).unwrap_or_default(),
            genres: genres.unwrap_or_default(),
        })
    }

    /// Library totals summed over the resolved sections.
    pub async fn stats(&self) -> Result<StatsView, AdapterError> {
        let sections = self.resolve_sections().await?;
        self.stats_in(&sections).await
    }

    async fn stats_in(&self, sections: &[String]) -> Result<StatsView, AdapterError> {
        let mut stats = StatsView {
            total_albums: 0,
            total_artists: 0,
            total_tracks: 0,
        };
        for section in sections {
            stats.total_albums += self.count(section, 9).await?;
            stats.total_artists += self.count(section, 8).await?;
            stats.total_tracks += self.count(section, 10).await?;
        }
        Ok(stats)
    }

    /// Rescan the music sections pinned in the server settings, or every
    /// music section when none is pinned:
    /// `GET /library/sections/{key}/refresh` each, 200 with no body to
    /// read. Taken from Plex's published API (the "Refresh" section call)
    /// and never run against a real Plex server. No music section to
    /// rescan reads as not set up.
    pub async fn refresh_sections(&self) -> Result<(), AdapterError> {
        let sections = self.resolve_sections().await?;
        if sections.is_empty() {
            return Err(AdapterError::NotConfigured);
        }
        for section in sections {
            let endpoint = format!("/library/sections/{section}/refresh");
            let request = self
                .http
                .client()
                .get(self.url(&endpoint)?)
                .headers(self.headers());
            self.http
                .send(&endpoint, request)
                .await?
                .acknowledged()
                .await?;
        }
        Ok(())
    }

    pub(super) fn require_configured(&self) -> Result<(), AdapterError> {
        if self.is_configured() {
            Ok(())
        } else {
            Err(AdapterError::NotConfigured)
        }
    }

    fn section_cache_key(&self) -> SectionCacheKey {
        (
            self.base_url().to_lowercase(),
            CacheKey::secret_tag(&self.token),
        )
    }

    /// Pinned sections, or every music section when nothing is pinned.
    pub(super) async fn resolve_sections(&self) -> Result<Vec<String>, AdapterError> {
        self.require_configured()?;
        if !self.section_ids.is_empty() {
            return Ok(filter_plain_sections(self.section_ids.clone()));
        }
        let cache_key = self.section_cache_key();
        if let Some(cached) = self.section_cache.get(&cache_key, self.clock.now_ms()) {
            return Ok(cached);
        }
        let sections = filter_plain_sections(
            self.music_libraries()
                .await?
                .into_iter()
                .map(|(key, _)| key)
                .collect(),
        );
        self.section_cache
            .put(cache_key, self.clock.now_ms(), sections.clone());
        Ok(sections)
    }

    /// `totalSize` for one section and item type via a zero-size query.
    async fn count(&self, section: &str, item_type: u8) -> Result<i64, AdapterError> {
        let item_type = item_type.to_string();
        let container = self
            .request(
                &format!("/library/sections/{section}/all"),
                &params(&[
                    ("type", &item_type),
                    ("X-Plex-Container-Start", "0"),
                    ("X-Plex-Container-Size", "0"),
                ]),
            )
            .await?;
        Ok(container.total_size.unwrap_or(0))
    }

    pub(super) fn headers(&self) -> reqwest::header::HeaderMap {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&self.token) {
            headers.insert("X-Plex-Token", value);
        }
        headers.insert(
            "X-Plex-Product",
            reqwest::header::HeaderValue::from_static("DroppedNeedle"),
        );
        headers.insert(
            "X-Plex-Version",
            reqwest::header::HeaderValue::from_static("1.0"),
        );
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        if !self.client_id.is_empty()
            && let Ok(value) = reqwest::header::HeaderValue::from_str(&self.client_id)
        {
            headers.insert("X-Plex-Client-Identifier", value);
        }
        headers
    }

    /// GET a JSON endpoint and unwrap `MediaContainer`.
    pub(super) async fn request(
        &self,
        endpoint: &str,
        pairs: &[(String, String)],
    ) -> Result<Container, AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let url = self.url(endpoint)?;
        let request = self
            .http
            .client()
            .get(url.clone())
            .query(pairs)
            .headers(self.headers());
        let answer = self.http.send(endpoint, request).await?;
        self.maybe_upgrade_base(url.as_str(), answer.url());
        let envelope: Envelope = answer.json().await?;
        Ok(envelope.container)
    }

    /// GET image bytes (thumbs, composites), read under the image size
    /// cap. A missing content type falls back to `fallback_content_type`.
    pub(super) async fn image(
        &self,
        endpoint: &str,
        pairs: &[(String, String)],
        accept_image: bool,
        fallback_content_type: &str,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let mut headers = self.headers();
        if accept_image {
            headers.insert(
                reqwest::header::ACCEPT,
                reqwest::header::HeaderValue::from_static("image/*"),
            );
        }
        let request = self
            .http
            .client()
            .get(self.url(endpoint)?)
            .query(pairs)
            .headers(headers);
        self.http
            .send(endpoint, request)
            .await?
            .image(fallback_content_type)
            .await
    }

    /// Persist an http->https base upgrade when the redirect swapped only
    /// the scheme on the same host, port, and path.
    fn maybe_upgrade_base(&self, requested: &str, final_url: &reqwest::Url) {
        let Ok(before) = reqwest::Url::parse(requested) else {
            return;
        };
        if before.scheme() != "http"
            || final_url.scheme() != "https"
            || before.host_str() != final_url.host_str()
            || before.port() != final_url.port()
            || before.path() != final_url.path()
        {
            return;
        }
        if let Ok(mut guard) = self.base_url.write() {
            let upgraded = format!("https://{}", guard.trim_start_matches("http://"));
            if upgraded != *guard && guard.starts_with("http://") {
                *guard = upgraded;
            }
        }
    }
}

pub(super) fn album_views<'a>(
    rows: impl Iterator<Item = &'a Metadata>,
) -> Result<Vec<AlbumView>, AdapterError> {
    rows.map(album_view).collect()
}

/// The image address the browser asks for. Only an id the image route
/// would accept gets one, so a server's id cannot steer the browser to
/// another path of the app.
pub(super) fn image_url(id: &str) -> Option<String> {
    request_id(id)
        .ok()
        .map(|id| format!("/api/v3/remotes/plex/images/{id}"))
}

pub(super) fn track_views<'a>(
    rows: impl Iterator<Item = &'a Metadata>,
) -> Result<Vec<TrackView>, AdapterError> {
    rows.map(track_view).collect()
}

pub(super) fn album_view(album: &Metadata) -> Result<AlbumView, AdapterError> {
    let id = album.rating_key()?.to_owned();
    Ok(AlbumView {
        source: SourceName::Plex,
        image_url: album.has_thumb().then(|| image_url(&id)).flatten(),
        title: album.title.clone().unwrap_or_else(|| "Unknown".to_owned()),
        artist_name: album.parent_title.clone().unwrap_or_default(),
        artist_id: non_empty(album.parent_rating_key.as_deref()),
        year: album.year.and_then(|year| i32::try_from(year).ok()),
        genre: album
            .genre
            .iter()
            .filter_map(|genre| genre.tag.clone())
            .find(|tag| !tag.is_empty()),
        track_count: album.leaf_count.and_then(|count| i32::try_from(count).ok()),
        release_mbid: album.mbid(),
        release_group_mbid: None,
        artist_mbid: None,
        id,
    })
}

pub(super) fn artist_view(artist: &Metadata) -> Result<ArtistView, AdapterError> {
    let id = artist.rating_key()?.to_owned();
    Ok(ArtistView {
        source: SourceName::Plex,
        image_url: artist.has_thumb().then(|| image_url(&id)).flatten(),
        name: artist.title.clone().unwrap_or_else(|| "Unknown".to_owned()),
        album_count: None,
        artist_mbid: artist.mbid(),
        id,
    })
}

pub(super) fn track_view(track: &Metadata) -> Result<TrackView, AdapterError> {
    let id = track.rating_key()?.to_owned();
    let parent = non_empty(track.parent_rating_key.as_deref());
    Ok(TrackView {
        source: SourceName::Plex,
        image_url: parent.as_deref().and_then(image_url),
        title: track.title.clone().unwrap_or_else(|| "Unknown".to_owned()),
        album_name: track.parent_title.clone().unwrap_or_default(),
        album_id: parent,
        artist_name: track.grandparent_title.clone().unwrap_or_default(),
        artist_id: None,
        track_number: track.index.and_then(|number| i32::try_from(number).ok()),
        disc_number: track
            .parent_index
            .and_then(|number| i32::try_from(number).ok()),
        duration_secs: track.duration.map(|ms| ms / 1000),
        year: track.year.and_then(|year| i32::try_from(year).ok()),
        recording_mbid: track.mbid(),
        part_key: track.part_key(),
        // Plex's `Media` codec and container are not recorded from a real
        // server yet, so a Plex track's format is left unknown.
        format: None,
        bit_depth: None,
        id,
    })
}

pub(super) fn empty_page<T>() -> RemotePage<T> {
    RemotePage {
        items: Vec::new(),
        total: 0,
    }
}

pub(super) fn non_empty(value: Option<&str>) -> Option<String> {
    value.filter(|text| !text.is_empty()).map(str::to_owned)
}

/// Keep only plain section ids safe to interpolate into Plex request paths.
fn filter_plain_sections(sections: Vec<String>) -> Vec<String> {
    sections
        .into_iter()
        .filter(|section| {
            let plain = request_id(section).is_ok();
            if !plain {
                tracing::warn!("skipping a Plex music section whose id is not a plain id");
            }
            plain
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::image_url;

    #[test]
    fn image_addresses_need_a_plain_id() {
        for hostile in ["../../settings", "123?size=1", "123/../x", ""] {
            assert_eq!(image_url(hostile), None, "{hostile:?}");
        }
        assert_eq!(
            image_url("123").as_deref(),
            Some("/api/v3/remotes/plex/images/123")
        );
    }
}
