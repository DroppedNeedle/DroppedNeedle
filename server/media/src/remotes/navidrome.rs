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

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use droppedneedle_kernel::clock::{Clock, SystemClock};

use super::source::{AdapterError, AlbumBrowse, ArtistBrowse, RemotePage, TrackBrowse};

use super::models::{
    AlbumView, ArtistIndexEntry, ArtistView, FavoritesView, HistoryPage, HubView, InfoView,
    LyricLine, LyricsView, PlaylistDetail, PlaylistSummary, SearchResults, SessionView,
    SessionsView, SourceName, StatsView, TrackView, audio_format,
};
use super::navidrome_models::{Album, Artist, Body, Envelope, Playlist, Song};
use super::transport::{RemoteHttp, request_id};
use super::warmup::{INDEX_MAX_PAGES, INDEX_PAGE, IndexedAlbum, indexed};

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

struct CachedStats {
    fetched_at_ms: i64,
    stats: StatsView,
}

/// In-memory 60s cache of Navidrome library stats, keyed by server identity,
/// username, and folder scope so settings changes or different folder
/// preferences never return stale totals.
#[derive(Default)]
pub struct NavidromeStatsCache {
    entries: Mutex<HashMap<StatsCacheKey, CachedStats>>,
}

impl NavidromeStatsCache {
    /// Cached stats for `key` while fresh at `now_ms`.
    pub fn get(&self, key: &StatsCacheKey, now_ms: i64) -> Option<StatsView> {
        self.lock()
            .get(key)
            .filter(|cached| now_ms - cached.fetched_at_ms < STATS_CACHE_TTL_MS)
            .map(|cached| cached.stats.clone())
    }

    /// Store freshly computed stats, dropping stale entries.
    pub fn put(&self, key: StatsCacheKey, now_ms: i64, stats: StatsView) {
        let mut entries = self.lock();
        entries.retain(|_, cached| now_ms - cached.fetched_at_ms < STATS_CACHE_TTL_MS);
        entries.insert(
            key,
            CachedStats {
                fetched_at_ms: now_ms,
                stats,
            },
        );
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<StatsCacheKey, CachedStats>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Query pairs, owned.
type Params = Vec<(String, String)>;

fn params(pairs: &[(&str, &str)]) -> Params {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// Navidrome browse client. Built per request from the caller's resolved
/// connection plus their folder scope.
pub struct NavidromeAdapter {
    http: RemoteHttp,
    base_url: String,
    username: String,
    password: String,
    folder_ids: Option<Vec<String>>,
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

    /// One page of albums. Quirk (v2): the total is the stats total
    /// when the page is full, `offset + len` otherwise.
    pub async fn albums(
        &self,
        browse: &AlbumBrowse,
    ) -> Result<RemotePage<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_page());
        }
        let list_type = if !browse.genre.is_empty() {
            "byGenre"
        } else {
            match browse.sort_by.as_str() {
                "date_added" => "newest",
                "year" => "byYear",
                _ => "alphabeticalByName",
            }
        };
        let span = if browse.descending {
            (9999, 0)
        } else {
            (0, 9999)
        };
        let years = (list_type == "byYear").then_some(span);
        let genre = (!browse.genre.is_empty()).then_some(browse.genre.as_str());
        let mut raw = self
            .album_list(list_type, browse.limit, browse.offset, genre, years)
            .await?;
        if needs_reverse(&browse.sort_by, browse.descending, genre.is_some()) {
            raw.reverse();
        }
        let items: Vec<AlbumView> = raw
            .iter()
            .filter(|album| known_name(album.display_name()))
            .map(album_view)
            .collect();
        let total = if items.len() as i64 >= browse.limit {
            self.stats()
                .await
                .map(|stats| stats.total_albums)
                .unwrap_or_else(|_| browse.offset + items.len() as i64 + 1)
        } else {
            browse.offset + items.len() as i64
        };
        Ok(RemotePage { items, total })
    }

    /// One album by id. Out-of-scope ids read as absent, and an empty scope
    /// reads every detail as absent.
    pub async fn album_detail(&self, id: &str) -> Result<Option<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(None);
        }
        let Some(album) = self.get_album(id).await? else {
            return Ok(None);
        };
        if self.folder_ids.is_some() && !self.album_in_scope(&album).await? {
            return Ok(None);
        }
        Ok(Some(album_view(&album)))
    }

    /// Album tracks in track order.
    pub async fn album_tracks(&self, id: &str) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .get_album(id)
            .await?
            .map(|album| album.song.iter().map(track_view).collect())
            .unwrap_or_default())
    }

    /// One page of artists. Navidrome answers the whole artist list, so
    /// paging slices client-side after an optional name filter.
    pub async fn artists(
        &self,
        browse: &ArtistBrowse,
    ) -> Result<RemotePage<ArtistView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_page());
        }
        let mut artists = self.artist_list().await?;
        if !browse.search.is_empty() {
            let needle = browse.search.to_lowercase();
            artists.retain(|artist| artist.name.to_lowercase().contains(&needle));
        }
        artists.sort_by(|left, right| left.name.cmp(&right.name));
        if browse.descending {
            artists.reverse();
        }
        let total = artists.len() as i64;
        let items = artists
            .into_iter()
            .skip(browse.offset.max(0) as usize)
            .take(browse.limit.max(0) as usize)
            .collect();
        Ok(RemotePage { items, total })
    }

    /// Alphabetic artist index straight from `getArtists`.
    pub async fn artist_index(&self) -> Result<Vec<ArtistIndexEntry>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        let body = self.request("/rest/getArtists", &[]).await?;
        Ok(body
            .artists
            .unwrap_or_default()
            .index
            .into_iter()
            .map(|bucket| ArtistIndexEntry {
                name: bucket.name,
                artists: bucket.artist.iter().map(artist_view).collect(),
            })
            .collect())
    }

    /// One artist by id. Out-of-scope ids read as absent.
    pub async fn artist_detail(&self, id: &str) -> Result<Option<ArtistView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(None);
        }
        if self.folder_ids.is_some() {
            let artists = self.artist_list().await?;
            if !artists.iter().any(|artist| artist.id == id) {
                return Ok(None);
            }
        }
        let body = self
            .unscoped_request("/rest/getArtist", &params(&[("id", id)]))
            .await?;
        Ok(body.artist.as_ref().map(artist_view))
    }

    /// Track browse via `search3`. An empty query is spelled `""`, and the
    /// total follows the same stats-or-heuristic rule as albums.
    pub async fn tracks(
        &self,
        browse: &TrackBrowse,
    ) -> Result<RemotePage<TrackView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_page());
        }
        let query = if browse.search.is_empty() {
            "\"\""
        } else {
            browse.search.as_str()
        };
        let limit = browse.limit.to_string();
        let offset = browse.offset.to_string();
        let pairs = params(&[
            ("query", query),
            ("artistCount", "0"),
            ("albumCount", "0"),
            ("songCount", &limit),
            ("songOffset", &offset),
        ]);
        let body = self.request("/rest/search3", &pairs).await?;
        let items: Vec<TrackView> = body
            .search_result3
            .unwrap_or_default()
            .song
            .iter()
            .map(track_view)
            .collect();
        let total = if items.len() as i64 >= browse.limit {
            self.stats()
                .await
                .map(|stats| stats.total_tracks)
                .unwrap_or_else(|_| browse.offset + items.len() as i64 + 1)
        } else {
            browse.offset + items.len() as i64
        };
        Ok(RemotePage { items, total })
    }

    /// Unified search across the three `search3` buckets.
    pub async fn search(&self, query: &str, limit: i64) -> Result<SearchResults, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(SearchResults {
                artists: Vec::new(),
                albums: Vec::new(),
                tracks: Vec::new(),
            });
        }
        let limit = limit.to_string();
        let pairs = params(&[
            ("query", query),
            ("artistCount", &limit),
            ("albumCount", &limit),
            ("songCount", &limit),
        ]);
        let result = self
            .request("/rest/search3", &pairs)
            .await?
            .search_result3
            .unwrap_or_default();
        Ok(SearchResults {
            artists: result.artist.iter().map(artist_view).collect(),
            albums: result.album.iter().map(album_view).collect(),
            tracks: result.song.iter().map(track_view).collect(),
        })
    }

    /// Recently played albums via `getAlbumList2 type=recent`.
    pub async fn recent(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        self.album_feed("recent", limit).await
    }

    /// Recently added albums via `getAlbumList2 type=newest`.
    pub async fn recently_added(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        self.album_feed("newest", limit).await
    }

    /// Starred artists, albums, and songs via `getStarred2`, up to `limit`
    /// of each (the endpoint answers everything at once).
    pub async fn favorites(&self, limit: i64) -> Result<FavoritesView, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_favorites());
        }
        let limit = limit.max(0) as usize;
        let starred = self
            .request("/rest/getStarred2", &[])
            .await?
            .starred2
            .unwrap_or_default();
        Ok(FavoritesView {
            artists: starred.artist.iter().take(limit).map(artist_view).collect(),
            albums: starred
                .album
                .iter()
                .filter(|album| known_name(album.display_name()))
                .take(limit)
                .map(album_view)
                .collect(),
            tracks: starred.song.iter().take(limit).map(track_view).collect(),
        })
    }

    /// Genre labels via `getGenres`, unscoped.
    pub async fn genres(&self) -> Result<Vec<String>, AdapterError> {
        self.require_configured()?;
        let body = self.unscoped_request("/rest/getGenres", &[]).await?;
        Ok(body
            .genres
            .unwrap_or_default()
            .genre
            .into_iter()
            .filter_map(|genre| genre.value.or(genre.name))
            .filter(|name| !name.is_empty())
            .collect())
    }

    /// Songs carrying one genre via `getSongsByGenre`.
    pub async fn genre_songs(
        &self,
        genre: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        let (limit, offset) = (limit.to_string(), offset.to_string());
        let pairs = params(&[("genre", genre), ("count", &limit), ("offset", &offset)]);
        let body = self.request("/rest/getSongsByGenre", &pairs).await?;
        Ok(songs(body.songs_by_genre))
    }

    /// Playlists via `getPlaylists`.
    pub async fn playlists(&self) -> Result<Vec<PlaylistSummary>, AdapterError> {
        self.require_configured()?;
        let body = self.unscoped_request("/rest/getPlaylists", &[]).await?;
        Ok(body
            .playlists
            .unwrap_or_default()
            .playlist
            .iter()
            .map(playlist_summary)
            .collect())
    }

    /// One playlist with entries via `getPlaylist`. None is absence.
    pub async fn playlist_detail(&self, id: &str) -> Result<Option<PlaylistDetail>, AdapterError> {
        self.require_configured()?;
        let body = self
            .unscoped_request("/rest/getPlaylist", &params(&[("id", id)]))
            .await?;
        Ok(body.playlist.map(|playlist| PlaylistDetail {
            tracks: playlist.entry.iter().map(track_view).collect(),
            playlist: playlist_summary(&playlist),
        }))
    }

    /// Artist info passthrough via `getArtistInfo2`. Empty when the server
    /// declines (Last.fm often unconfigured); unreachable still errors.
    pub async fn artist_info(&self, id: &str) -> Result<InfoView, AdapterError> {
        self.require_configured()?;
        let info = self
            .declinable("/rest/getArtistInfo2", &params(&[("id", id)]))
            .await?
            .and_then(|body| body.artist_info2)
            .unwrap_or_default();
        Ok(InfoView {
            source: SourceName::Navidrome,
            id: id.to_owned(),
            biography: info.biography.clone().unwrap_or_default(),
            musicbrainz_id: info.music_brainz_id.clone().unwrap_or_default(),
            image_url: web_link(Some(&info.best_image())),
            lastfm_url: web_link(info.last_fm_url.as_deref()),
            similar_artists: info.similar_artist.iter().map(artist_view).collect(),
        })
    }

    /// Album info passthrough via `getAlbumInfo2`, with the same
    /// decline-to-empty rule.
    pub async fn album_info(&self, id: &str) -> Result<InfoView, AdapterError> {
        self.require_configured()?;
        let info = self
            .declinable("/rest/getAlbumInfo2", &params(&[("id", id)]))
            .await?
            .and_then(|body| body.album_info)
            .unwrap_or_default();
        Ok(InfoView {
            source: SourceName::Navidrome,
            id: id.to_owned(),
            biography: info.notes.clone().unwrap_or_default(),
            musicbrainz_id: info.music_brainz_id.clone().unwrap_or_default(),
            image_url: web_link(Some(&info.best_image())),
            lastfm_url: web_link(info.last_fm_url.as_deref()),
            similar_artists: Vec::new(),
        })
    }

    /// Lyrics: structured `getLyricsBySongId` first, classic
    /// artist/title `getLyrics` when the caller supplies both. None when
    /// the server has nothing. Declined calls read as empty, not errors.
    pub async fn lyrics(
        &self,
        id: &str,
        artist: Option<&str>,
        title: Option<&str>,
    ) -> Result<Option<LyricsView>, AdapterError> {
        self.require_configured()?;
        let structured = self
            .declinable("/rest/getLyricsBySongId", &params(&[("id", id)]))
            .await?
            .and_then(|body| body.lyrics_list)
            .unwrap_or_default();
        if let Some(best) = structured.structured_lyrics.first() {
            let lines: Vec<LyricLine> = best
                .line
                .iter()
                .map(|line| LyricLine {
                    text: line.value.clone().unwrap_or_default(),
                    start_ms: if best.synced { line.start } else { None },
                })
                .collect();
            let has_text = lines.iter().any(|line| !line.text.trim().is_empty());
            let has_timing = lines.iter().any(|line| line.start_ms.is_some());
            if has_text || has_timing {
                let text = lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(Some(LyricsView {
                    source: SourceName::Navidrome,
                    text,
                    is_synced: best.synced,
                    lines,
                }));
            }
        }
        let (Some(artist), Some(title)) = (artist, title) else {
            return Ok(None);
        };
        let text = self
            .declinable(
                "/rest/getLyrics",
                &params(&[("artist", artist), ("title", title)]),
            )
            .await?
            .and_then(|body| body.lyrics)
            .and_then(|lyrics| lyrics.value)
            .unwrap_or_default();
        if text.is_empty() {
            return Ok(None);
        }
        Ok(Some(LyricsView {
            source: SourceName::Navidrome,
            text,
            is_synced: false,
            lines: Vec::new(),
        }))
    }

    /// Top songs for one artist via `getTopSongs`. Empty when declined.
    pub async fn top_songs(
        &self,
        artist: &str,
        limit: i64,
    ) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let limit = limit.to_string();
        let body = self
            .declinable(
                "/rest/getTopSongs",
                &params(&[("artist", artist), ("count", &limit)]),
            )
            .await?;
        Ok(songs(body.and_then(|body| body.top_songs)))
    }

    /// Random songs via `getRandomSongs`, folder-scoped
    /// (`size` + optional `genre`). Empty when declined.
    pub async fn random(&self, limit: i64, genre: &str) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let mut pairs = vec![("size".to_owned(), limit.to_string())];
        if !genre.is_empty() {
            pairs.push(("genre".to_owned(), genre.to_owned()));
        }
        let body = match self.request("/rest/getRandomSongs", &pairs).await {
            Ok(body) => Some(body),
            Err(AdapterError::Api(detail)) => {
                tracing::debug!(%detail, "navidrome declined getRandomSongs");
                None
            }
            Err(other) => return Err(other),
        };
        Ok(songs(body.and_then(|body| body.random_songs)))
    }

    /// Similar songs via `getSimilarSongs2`. Empty when declined.
    pub async fn similar(&self, id: &str, limit: i64) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let limit = limit.to_string();
        let body = self
            .declinable(
                "/rest/getSimilarSongs2",
                &params(&[("id", id), ("count", &limit)]),
            )
            .await?;
        Ok(songs(body.and_then(|body| body.similar_songs2)))
    }

    /// Now-playing entries via `getNowPlaying`, shaped as sessions.
    pub async fn sessions(&self) -> Result<SessionsView, AdapterError> {
        self.require_configured()?;
        let body = self.unscoped_request("/rest/getNowPlaying", &[]).await?;
        let sessions = body
            .now_playing
            .unwrap_or_default()
            .entry
            .into_iter()
            .map(|entry| {
                let duration_ms = entry.duration.unwrap_or(0) * 1000;
                let minutes_ago = entry.minutes_ago.unwrap_or(0);
                let text = |value: &Option<String>| value.clone().unwrap_or_default();
                SessionView {
                    source: SourceName::Navidrome,
                    session_id: format!(
                        "{}:{}:{}:{}",
                        text(&entry.username),
                        text(&entry.player_name),
                        text(&entry.album_id),
                        text(&entry.title),
                    ),
                    user_name: text(&entry.username),
                    device_name: text(&entry.player_name),
                    track_title: text(&entry.title),
                    artist_name: text(&entry.artist),
                    album_name: text(&entry.album),
                    // getNowPlaying reports only minutes since the play
                    // started, so the position is estimated from it.
                    progress_ms: if minutes_ago > 0 {
                        (duration_ms - minutes_ago * 60_000).max(0)
                    } else {
                        0
                    },
                    duration_ms,
                    // getNowPlaying carries no play/pause state.
                    is_paused: false,
                    image_url: cover_url(entry.cover_art.as_deref()),
                }
            })
            .collect();
        Ok(SessionsView {
            source: SourceName::Navidrome,
            sessions,
        })
    }

    /// Navidrome exposes no listening-history endpoint.
    pub async fn history(&self, _limit: i64, _offset: i64) -> Result<HistoryPage, AdapterError> {
        Err(AdapterError::Unsupported(
            "Navidrome has no listening-history endpoint".to_owned(),
        ))
    }

    /// Cover-art bytes for a cover-art id via `getCoverArt`.
    pub async fn image_bytes(
        &self,
        id: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        self.require_configured()?;
        let size = size.to_string();
        self.image(
            "/rest/getCoverArt",
            &params(&[("id", id), ("size", &size)]),
            "image/jpeg",
        )
        .await
    }

    /// The direct audio request for one song id via `/rest/stream`
    /// The caller sends it, by range when it
    /// seeks.
    pub fn audio_request(&self, id: &str) -> Result<reqwest::Request, AdapterError> {
        self.require_configured()?;
        let mut query = auth_params(&self.username, &self.password);
        query.extend(params(&[("id", id)]));
        self.http
            .client()
            .get(RemoteHttp::url(&self.base_url, "/rest/stream")?)
            .query(&query)
            .build()
            .map_err(super::transport::transport)
    }

    /// Now-playing report via `/rest/scrobble` with `submission=false`
    pub async fn report_now_playing(&self, id: &str) -> Result<(), AdapterError> {
        self.require_configured()?;
        self.unscoped_request(
            "/rest/scrobble",
            &params(&[("id", id), ("submission", "false")]),
        )
        .await?;
        Ok(())
    }

    /// Scrobble via `/rest/scrobble` with the play time in unix millis
    pub async fn scrobble(&self, id: &str, time_ms: i64) -> Result<(), AdapterError> {
        self.require_configured()?;
        let time = time_ms.to_string();
        self.unscoped_request("/rest/scrobble", &params(&[("id", id), ("time", &time)]))
            .await?;
        Ok(())
    }

    /// Playlist cover: the playlist's own `coverArt` id resolved through
    /// `getCoverArt`.
    pub async fn playlist_cover_bytes(
        &self,
        id: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        let body = self
            .unscoped_request("/rest/getPlaylist", &params(&[("id", id)]))
            .await?;
        let cover_art = body
            .playlist
            .and_then(|playlist| playlist.cover_art)
            .filter(|cover| !cover.is_empty())
            .ok_or(AdapterError::NotFound)?;
        self.image_bytes(&cover_art, size).await
    }

    /// The first `search3` album carrying `mbid` as its `musicBrainzId`,
    /// inside the folder scope.
    pub async fn mbid_search(&self, mbid: &str) -> Result<Option<String>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(None);
        }
        let pairs = params(&[
            ("query", mbid),
            ("artistCount", "0"),
            ("albumCount", "50"),
            ("songCount", "0"),
        ]);
        let result = self
            .request("/rest/search3", &pairs)
            .await?
            .search_result3
            .unwrap_or_default();
        Ok(result
            .album
            .iter()
            .find(|album| album.music_brainz_id.as_deref() == Some(mbid))
            .map(|album| album.id.clone()))
    }

    /// Every album that carries a `musicBrainzId`, listed folder by folder
    /// with `getAlbumList2` so each entry records its folder, at most `cap`
    /// entries.
    pub async fn album_index(&self, cap: usize) -> Result<Vec<IndexedAlbum>, AdapterError> {
        let mut index = Vec::new();
        let mut pages = 0;
        for (folder, _) in self.music_folders().await? {
            let lister = self.in_folder(&folder);
            let mut offset = 0;
            while index.len() < cap && pages < INDEX_MAX_PAGES {
                pages += 1;
                let page = lister
                    .album_list("alphabeticalByName", INDEX_PAGE, offset, None, None)
                    .await?;
                for album in &page {
                    if let Some(entry) = album
                        .music_brainz_id
                        .as_deref()
                        .and_then(|mbid| indexed(mbid, &album.id, Some(&folder)))
                    {
                        index.push(entry);
                    }
                }
                if (page.len() as i64) < INDEX_PAGE {
                    break;
                }
                offset += INDEX_PAGE;
            }
        }
        index.truncate(cap);
        Ok(index)
    }

    /// The same account scoped to one folder.
    fn in_folder(&self, folder: &str) -> Self {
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

    fn require_configured(&self) -> Result<(), AdapterError> {
        if self.is_configured() {
            Ok(())
        } else {
            Err(AdapterError::NotConfigured)
        }
    }

    /// True when the caller picked folders but none survived resolution.
    /// Every scoped call fails closed then, without any request.
    fn scope_is_empty(&self) -> bool {
        matches!(&self.folder_ids, Some(ids) if ids.is_empty())
    }

    /// One album feed (`recent`, `newest`), named albums only.
    async fn album_feed(
        &self,
        list_type: &str,
        limit: i64,
    ) -> Result<Vec<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        let raw = self.album_list(list_type, limit, 0, None, None).await?;
        Ok(raw
            .iter()
            .filter(|album| known_name(album.display_name()))
            .map(album_view)
            .collect())
    }

    /// `getAlbum`, unscoped. None is absence.
    async fn get_album(&self, id: &str) -> Result<Option<Album>, AdapterError> {
        match self
            .unscoped_request("/rest/getAlbum", &params(&[("id", id)]))
            .await
        {
            Ok(body) => Ok(body.album),
            Err(AdapterError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Scoped `getAlbumList2` with the genre/year parameter rules.
    async fn album_list(
        &self,
        list_type: &str,
        size: i64,
        offset: i64,
        genre: Option<&str>,
        years: Option<(i32, i32)>,
    ) -> Result<Vec<Album>, AdapterError> {
        let mut pairs = vec![
            ("type".to_owned(), list_type.to_owned()),
            ("size".to_owned(), size.to_string()),
            ("offset".to_owned(), offset.to_string()),
        ];
        if list_type == "byGenre"
            && let Some(genre) = genre
        {
            pairs.push(("genre".to_owned(), genre.to_owned()));
        }
        if list_type == "byYear" {
            let (from, to) = years.unwrap_or((0, 9999));
            pairs.push(("fromYear".to_owned(), from.to_string()));
            pairs.push(("toYear".to_owned(), to.to_string()));
        }
        let body = self.request("/rest/getAlbumList2", &pairs).await?;
        Ok(body.album_list2.unwrap_or_default().album)
    }

    /// Full scoped artist list, flattened out of the index buckets.
    async fn artist_list(&self) -> Result<Vec<ArtistView>, AdapterError> {
        let body = self.request("/rest/getArtists", &[]).await?;
        Ok(body
            .artists
            .unwrap_or_default()
            .index
            .iter()
            .flat_map(|bucket| bucket.artist.iter().map(artist_view))
            .collect())
    }

    /// Scope check for album detail: the album must appear in a scoped
    /// name search.
    async fn album_in_scope(&self, album: &Album) -> Result<bool, AdapterError> {
        let name = album.display_name();
        if !known_name(name) {
            return Ok(false);
        }
        let pairs = params(&[
            ("query", name),
            ("artistCount", "0"),
            ("albumCount", "500"),
            ("songCount", "0"),
        ]);
        let result = self
            .request("/rest/search3", &pairs)
            .await?
            .search_result3
            .unwrap_or_default();
        Ok(result
            .album
            .iter()
            .any(|candidate| candidate.id == album.id))
    }

    /// An unscoped call the server may decline (no Last.fm, no lyrics):
    /// a Subsonic error reads as `None`, everything else propagates.
    async fn declinable(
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
    async fn request(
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
    async fn unscoped_request(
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
    async fn image(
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

/// A link or image address the server supplied, kept only when it is a
/// web address. The browser gets it as a link target or an image source,
/// so any other scheme comes out empty.
/// What is passed on is the parsed address, always `scheme://host/...`,
/// never the server's own spelling: the parser accepts forms such as
/// `https:/path` that a browser would resolve against this app's address.
fn web_link(link: Option<&str>) -> String {
    match reqwest::Url::parse(link.unwrap_or_default()) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url.into(),
        _ => String::new(),
    }
}

/// Subsonic token auth params with a fresh random salt per call.
fn auth_params(username: &str, password: &str) -> Params {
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

/// Client-side reversal rule for album sorts: descending name and
/// non-descending recency both reverse.
fn needs_reverse(sort_by: &str, descending: bool, has_genre: bool) -> bool {
    if has_genre {
        return false;
    }
    matches!(
        (sort_by, descending),
        ("name", true) | ("date_added", false)
    )
}

fn known_name(name: &str) -> bool {
    !name.is_empty() && name != "Unknown"
}

/// The image address the browser asks for. Only a plain id gets one, so a
/// server's id cannot steer the browser to another path of the app. A
/// colon is allowed besides: song cover ids are `dc-<album id>:<disc>_<stamp>`,
/// and the id goes to Navidrome as a query value, never a path.
fn cover_url(cover_art: Option<&str>) -> Option<String> {
    let cover = cover_art?;
    request_id(&cover.replace(':', "_")).ok()?;
    Some(format!("/api/v3/remotes/navidrome/images/{cover}"))
}

fn songs(list: Option<super::navidrome_models::Songs>) -> Vec<TrackView> {
    list.unwrap_or_default()
        .song
        .iter()
        .map(track_view)
        .collect()
}

fn album_view(album: &Album) -> AlbumView {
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

fn artist_view(artist: &Artist) -> ArtistView {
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

fn track_view(song: &Song) -> TrackView {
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
    }
}

fn playlist_summary(playlist: &Playlist) -> PlaylistSummary {
    let has_cover = playlist
        .cover_art
        .as_deref()
        .is_some_and(|cover| !cover.is_empty());
    PlaylistSummary {
        source: SourceName::Navidrome,
        image_url: has_cover
            .then(|| request_id(&playlist.id).ok())
            .flatten()
            .map(|id| format!("/api/v3/remotes/navidrome/covers/playlists/{id}")),
        id: playlist.id.clone(),
        name: playlist.name.clone().unwrap_or_default(),
        track_count: playlist.song_count.unwrap_or(0),
        duration_secs: playlist.duration.unwrap_or(0),
        is_smart: false,
        is_imported: false,
    }
}

fn empty_page<T>() -> RemotePage<T> {
    RemotePage {
        items: Vec::new(),
        total: 0,
    }
}

fn empty_favorites() -> FavoritesView {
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
