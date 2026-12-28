//! Navidrome source adapter (Subsonic/OpenSubsonic API).
//!
//! Live-version-cited quirks, kept with their citations:
//!
//! - Catalog scoping rides repeated `musicFolderId` query params; "all"
//!   omits the param and an empty selection fails closed without any
//!   request. Verified against the Navidrome 0.62.0 live probe (2026-07-13):
//!   the probed single-folder server accepted the same `musicFolderId`
//!   twice and ignored an unknown folder for catalog endpoints. Two-folder
//!   behavior was not observable and the mock does not model it.
//! - Auth is the Subsonic token scheme: `t=md5(password+salt)` with a fresh
//!   3-byte hex salt per request, `v=1.16.1`, `c=droppedneedle`, `f=json`.
//!   HTTP 401/403 and Subsonic error codes 40/41 both mean auth failure.
//! - `getAlbumList2` answers no total; page totals come from stats when the
//!   page is full (`offset + len` otherwise), and stats sum `songCount`
//!   over a 500-row album scan. Track browse is `search3` with an empty
//!   query spelled `""`.
//! - Album sort names map `name`/`date_added`/`year` to Subsonic list types
//!   with client-side reversal for descending name and ascending recency.
//! - Verified against a throwaway Navidrome 0.62.0 (2026-10-26), two
//!   libraries, a `cover.png` in one album folder: the hub, album list,
//!   album and tracks, album and playlist covers, `getMusicFolders` and a
//!   saved folder narrowing albums, tracks and hub, and a ranged stream
//!   with HEAD all worked. Song cover ids are `dc-<album id>:1_0` (colon
//!   included). An album with no art still answers its own placeholder
//!   image (200, `image/webp`), and an unknown cover id answers a Subsonic
//!   error as JSON with HTTP 200, which the image route treats as missing.
//!
//! Payloads decode into the typed shapes in [`super::navidrome_models`]; a
//! payload missing an item id is an upstream error, not an empty item.

mod catalog;
mod playlists_playback;

use std::sync::Arc;

use droppedneedle_kernel::clock::{Clock, SystemClock};

use super::models::{
    AlbumView, ArtistView, FavoritesView, HubView, SourceName, StatsView, TrackView, audio_format,
};
use super::navidrome_models::{Album, Artist, Body, Envelope, Song, Songs};
use super::shared::{Params, TtlCache};
use super::source::{AdapterError, RemotePage};
use super::transport::{RemoteHttp, request_id};

/// Subsonic API version the adapter sends with each request.
const SUBSONIC_VERSION: &str = "1.16.1";

/// Client name sent on every Navidrome call.
const CLIENT_NAME: &str = "droppedneedle";

/// Stats album scan batch size.
const STATS_BATCH: i64 = 500;

/// How long a Navidrome library stats scan is reused in memory.
pub const STATS_CACHE_TTL_MS: i64 = 60_000;

/// Cache key for Navidrome stats: server identity (sha256 of lowercased
/// base URL), account username, and normalized folder scope.
type StatsCacheKey = (String, String, Option<Vec<String>>);

/// In-memory 60s cache of Navidrome library stats, keyed by server identity,
/// username, and folder scope so settings changes or different folder
/// preferences never return stale totals.
pub struct NavidromeStatsCache {
    cache: TtlCache<StatsCacheKey, StatsView>,
}

impl Default for NavidromeStatsCache {
    fn default() -> Self {
        Self {
            cache: TtlCache::new(STATS_CACHE_TTL_MS),
        }
    }
}

impl NavidromeStatsCache {
    /// Cached stats for `key` while fresh at `now_ms`.
    pub fn get(&self, key: &StatsCacheKey, now_ms: i64) -> Option<StatsView> {
        self.cache.get(key, now_ms)
    }

    /// Store freshly computed stats, dropping stale entries.
    pub fn put(&self, key: StatsCacheKey, now_ms: i64, stats: StatsView) {
        self.cache.put(key, now_ms, stats);
    }
}

/// Navidrome browse client. Built per request from the caller's resolved
/// connection plus their folder scope.
pub struct NavidromeAdapter {
    pub(super) http: RemoteHttp,
    pub(super) base_url: String,
    pub(super) username: String,
    pub(super) password: String,
    pub(super) folder_ids: Option<Vec<String>>,
    stats_cache: Arc<NavidromeStatsCache>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for NavidromeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavidromeAdapter")
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("folder_ids", &self.folder_ids)
            .finish_non_exhaustive()
    }
}

impl NavidromeAdapter {
    /// Build a client for one server. Empty URL, username, or password reads
    /// as unconfigured. The folder scope defaults to all folders. Kept for
    /// the adapter tests; the app builds clients through
    /// [`ConnectionResolver::client`](super::connections::ConnectionResolver::client).
    pub fn new(
        client: reqwest::Client,
        base_url: String,
        username: String,
        password: String,
    ) -> Self {
        Self::over(
            RemoteHttp::new(client, SourceName::Navidrome, None),
            base_url,
            username,
            password,
            Arc::default(),
            Arc::new(SystemClock),
        )
    }

    /// The same, over a configured HTTP layer and shared stats cache.
    pub(crate) fn over(
        http: RemoteHttp,
        base_url: String,
        username: String,
        password: String,
        stats_cache: Arc<NavidromeStatsCache>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            username,
            password,
            folder_ids: None,
            stats_cache,
            clock,
        }
    }

    /// Pin the catalog scope: `None` is all folders, `Some` lists the
    /// selected ids. An empty selection fails every scoped call closed.
    pub fn with_folders(mut self, folder_ids: Option<Vec<String>>) -> Self {
        self.folder_ids = folder_ids;
        self
    }

    /// True when URL, username, and password are present.
    pub fn is_configured(&self) -> bool {
        !self.base_url.is_empty() && !self.username.is_empty() && !self.password.is_empty()
    }

    /// Connectivity probe against `ping`. Returns the API version label.
    pub async fn validate_connection(&self) -> Result<String, AdapterError> {
        let body = self.request("/rest/ping", &[]).await?;
        Ok(format!(
            "Connected to Navidrome (API v{})",
            body.version.as_deref().unwrap_or("unknown")
        ))
    }

    /// Music folders exposed by the server. Unscoped by design: the folder
    /// preference UI lists everything before the user picks.
    pub async fn music_folders(&self) -> Result<Vec<(String, String)>, AdapterError> {
        self.require_configured()?;
        let body = self.unscoped_request("/rest/getMusicFolders", &[]).await?;
        Ok(body
            .music_folders
            .unwrap_or_default()
            .music_folder
            .into_iter()
            .map(|folder| (folder.id, folder.name.unwrap_or_default()))
            .collect())
    }

    /// Server identity for folder-preference staleness: sha256 of the
    /// casefolded base URL.
    pub fn server_identity(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(self.base_url.to_lowercase().as_bytes());
        hex_bytes(&hasher.finalize())
    }

    /// Hub highlights. Sections fail open to empty; an all-failed hub is an
    /// upstream error.
    pub async fn hub(&self) -> Result<HubView, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_hub());
        }
        let preview_fetch = async {
            let raw = self
                .album_list("alphabeticalByName", 12, 0, None, None)
                .await?;
            Ok::<Vec<AlbumView>, AdapterError>(
                raw.iter()
                    .filter(|album| known_name(album.display_name()))
                    .map(album_view)
                    .collect(),
            )
        };
        let (stats, recent, favorites, preview, genres) = tokio::join!(
            self.stats(),
            self.recent(20),
            self.favorites(50),
            preview_fetch,
            self.genres(),
        );
        let failures = [
            stats.is_err(),
            recent.is_err(),
            favorites.is_err(),
            preview.is_err(),
            genres.is_err(),
        ]
        .into_iter()
        .filter(|failed| *failed)
        .count();
        if failures == 5 {
            return Err(AdapterError::Api(
                "All Navidrome hub data requests failed".to_owned(),
            ));
        }
        let favorites = favorites.unwrap_or_else(|_| empty_favorites());
        Ok(HubView {
            source: SourceName::Navidrome,
            stats: stats.ok(),
            recently_played: recent.unwrap_or_default(),
            recently_added: Vec::new(),
            favorites: favorites.albums,
            favorite_artists: favorites.artists,
            most_played_artists: Vec::new(),
            all_albums_preview: preview.unwrap_or_default(),
            genres: genres.unwrap_or_default(),
        })
    }

    /// Cache key for stats, normalized over folder ids.
    fn stats_cache_key(&self) -> StatsCacheKey {
        let folders = self.folder_ids.as_ref().map(|ids| {
            let mut sorted = ids.clone();
            sorted.sort();
            sorted
        });
        (self.server_identity(), self.username.clone(), folders)
    }

    /// Library totals: artist count plus a 500-row album scan summing
    /// `songCount` for the track total.
    pub async fn stats(&self) -> Result<StatsView, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(zero_stats());
        }
        let cache_key = self.stats_cache_key();
        if let Some(cached) = self.stats_cache.get(&cache_key, self.clock.now_ms()) {
            return Ok(cached);
        }
        let artists = self.artist_list().await?;
        let mut total_albums: i64 = 0;
        let mut total_tracks: i64 = 0;
        let mut offset: i64 = 0;
        loop {
            let batch = self
                .album_list("alphabeticalByName", STATS_BATCH, offset, None, None)
                .await?;
            if batch.is_empty() {
                break;
            }
            total_albums += batch.len() as i64;
            total_tracks += batch
                .iter()
                .map(|album| album.song_count.unwrap_or(0))
                .sum::<i64>();
            if (batch.len() as i64) < STATS_BATCH {
                break;
            }
            offset += STATS_BATCH;
        }
        let stats = StatsView {
            total_albums,
            total_artists: artists.len() as i64,
            total_tracks,
        };
        self.stats_cache
            .put(cache_key, self.clock.now_ms(), stats.clone());
        Ok(stats)
    }

    /// The same account scoped to one folder.
    pub(super) fn in_folder(&self, folder: &str) -> Self {
        Self {
            http: self.http.clone(),
            base_url: self.base_url.clone(),
            username: self.username.clone(),
            password: self.password.clone(),
            folder_ids: Some(vec![folder.to_owned()]),
            stats_cache: Arc::clone(&self.stats_cache),
            clock: Arc::clone(&self.clock),
        }
    }

    /// Whether an album listed under folder `scope` is inside the folder
    /// scope. An album with no recorded folder is inside only the
    /// all-folders scope.
    pub fn holds(&self, scope: Option<&str>) -> bool {
        match (&self.folder_ids, scope) {
            (None, _) => true,
            (Some(ids), Some(folder)) => ids.iter().any(|id| id == folder),
            (Some(_), None) => false,
        }
    }

    pub(super) fn require_configured(&self) -> Result<(), AdapterError> {
        if self.is_configured() {
            Ok(())
        } else {
            Err(AdapterError::NotConfigured)
        }
    }

    /// True when the caller picked folders but none survived resolution.
    /// Every scoped call fails closed then, without any request.
    pub(super) fn scope_is_empty(&self) -> bool {
        matches!(&self.folder_ids, Some(ids) if ids.is_empty())
    }

    /// An unscoped call the server may decline (no Last.fm, no lyrics):
    /// a Subsonic error reads as `None`, everything else propagates.
    pub(super) async fn declinable(
        &self,
        endpoint: &str,
        pairs: &[(String, String)],
    ) -> Result<Option<Body>, AdapterError> {
        match self.unscoped_request(endpoint, pairs).await {
            Ok(body) => Ok(Some(body)),
            Err(AdapterError::Api(detail)) => {
                tracing::debug!(endpoint, %detail, "navidrome declined the call");
                Ok(None)
            }
            Err(AdapterError::NotFound) => Ok(None),
            Err(other) => Err(other),
        }
    }

    /// Start a library scan: the Subsonic `startScan`. Verified against a
    /// throwaway Navidrome 0.62.0 (2026-10-29): an admin gets status `ok`
    /// with a `scanStatus`; a user who is not an admin gets Subsonic error
    /// 50 ("not authorized"), read as a refused credential like 40 and 41.
    /// Both answer HTTP 200.
    pub async fn start_scan(&self) -> Result<(), AdapterError> {
        self.require_configured()?;
        let endpoint = "/rest/startScan";
        let request = self
            .http
            .client()
            .get(RemoteHttp::url(&self.base_url, endpoint)?)
            .query(&auth_params(&self.username, &self.password));
        let answer = self.http.send(endpoint, request).await?;
        if answer.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AdapterError::NotFound);
        }
        let body = answer.json::<Envelope>().await?.response;
        if body.status == "ok" {
            return Ok(());
        }
        let error = body.error.unwrap_or_default();
        Err(match error.code {
            40 | 41 | 50 => AdapterError::Auth,
            code => AdapterError::Api(format!("Subsonic error {code} on startScan")),
        })
    }

    /// Scoped call. Repeats one `musicFolderId` param per selected id;
    /// omits the param for the all-folders scope.
    pub(super) async fn request(
        &self,
        endpoint: &str,
        pairs: &[(String, String)],
    ) -> Result<Body, AdapterError> {
        let mut full: Params = pairs.to_vec();
        if let Some(ids) = &self.folder_ids {
            for id in ids {
                full.push(("musicFolderId".to_owned(), id.clone()));
            }
        }
        self.unscoped_request(endpoint, &full).await
    }

    /// Unscoped call: auth params plus Subsonic envelope handling.
    pub(super) async fn unscoped_request(
        &self,
        endpoint: &str,
        pairs: &[(String, String)],
    ) -> Result<Body, AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let mut query = auth_params(&self.username, &self.password);
        query.extend(pairs.iter().cloned());
        let request = self
            .http
            .client()
            .get(RemoteHttp::url(&self.base_url, endpoint)?)
            .query(&query);
        let envelope: Envelope = self.http.send(endpoint, request).await?.json().await?;
        let body = envelope.response;
        if body.status != "ok" {
            let error = body.error.unwrap_or_default();
            if error.code == 40 || error.code == 41 {
                return Err(AdapterError::Auth);
            }
            // Subsonic API error 70: "The requested data was not found."
            if error.code == 70 {
                return Err(AdapterError::NotFound);
            }
            return Err(AdapterError::Api(format!(
                "Subsonic error {}: {}",
                error.code,
                error
                    .message
                    .as_deref()
                    .unwrap_or("Unknown Subsonic API error")
            )));
        }
        Ok(body)
    }

    /// Cover-art bytes, read under the image size cap. Auth rides the same
    /// token params; a missing content type falls back to
    /// `fallback_content_type`.
    pub(super) async fn image(
        &self,
        endpoint: &str,
        pairs: &[(String, String)],
        fallback_content_type: &str,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let mut query = auth_params(&self.username, &self.password);
        query.extend(pairs.iter().cloned());
        let request = self
            .http
            .client()
            .get(RemoteHttp::url(&self.base_url, endpoint)?)
            .query(&query);
        self.http
            .send(endpoint, request)
            .await?
            .image(fallback_content_type)
            .await
    }
}

/// Subsonic token auth params with a fresh random salt per call.
pub(super) fn auth_params(username: &str, password: &str) -> Params {
    let mut salt_bytes = [0u8; 3];
    if getrandom::fill(&mut salt_bytes).is_err() {
        salt_bytes = [0x4e, 0x44, 0x21];
    }
    let salt = hex_bytes(&salt_bytes);
    let digest = md5::compute(format!("{password}{salt}"));
    vec![
        ("u".to_owned(), username.to_owned()),
        ("t".to_owned(), format!("{digest:x}")),
        ("s".to_owned(), salt),
        ("v".to_owned(), SUBSONIC_VERSION.to_owned()),
        ("c".to_owned(), CLIENT_NAME.to_owned()),
        ("f".to_owned(), "json".to_owned()),
    ]
}

pub(super) fn known_name(name: &str) -> bool {
    !name.is_empty() && name != "Unknown"
}

/// The image address the browser asks for. Only a plain id gets one, so a
/// server's id cannot steer the browser to another path of the app. A
/// colon is allowed besides: song cover ids are `dc-<album id>:<disc>_<stamp>`,
/// and the id goes to Navidrome as a query value, never a path.
pub(super) fn cover_url(cover_art: Option<&str>) -> Option<String> {
    let cover = cover_art?;
    request_id(&cover.replace(':', "_")).ok()?;
    Some(format!("/api/v3/remotes/navidrome/images/{cover}"))
}

pub(super) fn songs(list: Option<Songs>) -> Vec<TrackView> {
    list.unwrap_or_default()
        .song
        .iter()
        .map(track_view)
        .collect()
}

pub(super) fn album_view(album: &Album) -> AlbumView {
    AlbumView {
        source: SourceName::Navidrome,
        image_url: cover_url(album.cover_art.as_deref()),
        id: album.id.clone(),
        title: album.display_name().to_owned(),
        artist_name: album.artist.clone().unwrap_or_default(),
        artist_id: non_empty(album.artist_id.as_deref()),
        year: album.year.and_then(|year| i32::try_from(year).ok()),
        genre: non_empty(album.genre.as_deref()),
        track_count: album.song_count.and_then(|count| i32::try_from(count).ok()),
        release_mbid: non_empty(album.music_brainz_id.as_deref()),
        release_group_mbid: None,
        artist_mbid: None,
    }
}

pub(super) fn artist_view(artist: &Artist) -> ArtistView {
    ArtistView {
        source: SourceName::Navidrome,
        id: artist.id.clone(),
        name: artist.name.clone().unwrap_or_else(|| "Unknown".to_owned()),
        album_count: artist
            .album_count
            .and_then(|count| i32::try_from(count).ok()),
        artist_mbid: non_empty(artist.music_brainz_id.as_deref()),
        image_url: cover_url(artist.cover_art.as_deref()),
    }
}

pub(super) fn track_view(song: &Song) -> TrackView {
    TrackView {
        source: SourceName::Navidrome,
        id: song.id.clone(),
        title: song.title.clone().unwrap_or_else(|| "Unknown".to_owned()),
        album_name: song.album.clone().unwrap_or_default(),
        album_id: non_empty(song.album_id.as_deref()),
        artist_name: song.artist.clone().unwrap_or_default(),
        artist_id: non_empty(song.artist_id.as_deref()),
        track_number: song.track.and_then(|number| i32::try_from(number).ok()),
        disc_number: song
            .disc_number
            .and_then(|number| i32::try_from(number).ok()),
        duration_secs: song.duration,
        year: song.year.and_then(|year| i32::try_from(year).ok()),
        recording_mbid: non_empty(song.music_brainz_id.as_deref()),
        image_url: cover_url(song.cover_art.as_deref()),
        part_key: None,
        format: audio_format(None, song.suffix.as_deref()),
        bit_depth: song.bit_depth.filter(|&b| b > 0),
    }
}

pub(super) fn empty_page<T>() -> RemotePage<T> {
    RemotePage {
        items: Vec::new(),
        total: 0,
    }
}

pub(super) fn empty_favorites() -> FavoritesView {
    FavoritesView {
        artists: Vec::new(),
        albums: Vec::new(),
        tracks: Vec::new(),
    }
}

fn empty_hub() -> HubView {
    HubView {
        source: SourceName::Navidrome,
        stats: Some(zero_stats()),
        recently_played: Vec::new(),
        recently_added: Vec::new(),
        favorites: Vec::new(),
        favorite_artists: Vec::new(),
        most_played_artists: Vec::new(),
        all_albums_preview: Vec::new(),
        genres: Vec::new(),
    }
}

fn zero_stats() -> StatsView {
    StatsView {
        total_albums: 0,
        total_artists: 0,
        total_tracks: 0,
    }
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value.filter(|text| !text.is_empty()).map(str::to_owned)
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::{Envelope, cover_url, track_view};

    /// Navidrome 0.62.0's own answer: each song's suffix is its format, and
    /// an MP4 file, which names no codec, stays `m4a`.
    #[test]
    fn recorded_songs_carry_their_format() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/reference/compat/navidrome-0.62.0/getRandomSongs.json");
        let text = std::fs::read_to_string(path).expect("the recording reads");
        let body = serde_json::from_str::<serde_json::Value>(&text).unwrap()["body"].clone();
        let envelope: Envelope = serde_json::from_value(body).unwrap();
        let songs = envelope.response.random_songs.unwrap().song;
        let formats: Vec<_> = songs
            .iter()
            .map(|song| (song.title.clone().unwrap(), track_view(song).format))
            .collect();
        for (title, format) in [("One", "mp3"), ("Airbag", "flac"), ("Teardrop", "m4a")] {
            assert!(
                formats.contains(&(title.to_owned(), Some(format.to_owned()))),
                "{title}: {formats:?}"
            );
        }
    }

    #[test]
    fn image_addresses_need_a_plain_id() {
        for hostile in ["../../settings", "al-1?size=1", "al-1/../x", "", "a:/b"] {
            assert_eq!(cover_url(Some(hostile)), None, "{hostile:?}");
        }
        assert_eq!(
            cover_url(Some("al-1_2")).as_deref(),
            Some("/api/v3/remotes/navidrome/images/al-1_2")
        );
    }
}
