//! Jellyfin source adapter.
//!
//! Live-version-cited quirks, kept with their citations:
//!
//! - Auth rides `Authorization: MediaBrowser Token="<key>"`. Jellyfin 10.11
//!   dropped the legacy Emby auth: the same server API key gets 401 via
//!   `X-Emby-Token` / `X-MediaBrowser-Token` / `?api_key=` but 200 via this
//!   header (verified against Jellyfin 10.11.11 in issue #151, evidence
//!   table on `GET /System/Info`).
//! - `GET /Items/Latest` with `includeItemTypes=MusicAlbum` is the recently
//!   added feed; `GET /Search/Hints` (not `/Items`) backs free-text search
//!   and answers `SearchHints`.
//! - A 404 means absence and maps to `None`, never to an error.
//! - Playlist membership comes from `/Playlists/{id}/Items` filtered to
//!   `Type == "Audio"`; most-played lists sort by `PlayCount` and drop
//!   zero-play rows client-side.
//! - Art (verified against Jellyfin 10.10.6, 2026-10-26): a track whose
//!   album folder holds the cover has no Primary tag of its own, only
//!   `AlbumPrimaryImageTag`; a playlist has a Primary image drawn from its
//!   members; `/Items/{id}/Images/Primary` for an item without one is 404.
//!
//! Payloads decode into the typed shapes in [`super::jellyfin_models`]; a
//! payload missing an item id is an upstream error, not an empty item.

mod catalog;
mod playlists_playback;

pub use self::playlists_playback::ArtistPlays;

use serde::de::DeserializeOwned;

use super::jellyfin_models::{
    AuthenticatedUser, AuthenticationResult, Item, ItemPage, SearchHints, SystemInfo,
};
use super::models::{
    AlbumView, ArtistView, HubView, SourceName, StatsView, TrackView, audio_format,
};
use super::shared::{Params, params};
use super::source::{AdapterError, AlbumBrowse, RemotePage};
use super::transport::{RemoteHttp, request_id};

/// MBID index scan batch size.
pub(super) const MBID_BATCH: i64 = 500;

/// Jellyfin ticks per millisecond (ticks are 100ns).
pub(super) const TICKS_PER_MS: i64 = 10_000;

/// Jellyfin browse client. Built per request from the caller's resolved
/// connection; holds no cache.
pub struct JellyfinAdapter {
    pub(super) http: RemoteHttp,
    pub(super) base_url: String,
    api_key: String,
    pub(super) user_id: String,
}

impl std::fmt::Debug for JellyfinAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JellyfinAdapter")
            .field("base_url", &self.base_url)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

/// A Jellyfin user session from `AuthenticateByName`. The `Debug` impl
/// redacts the token.
pub struct JellyfinSession {
    /// Jellyfin-side user id.
    pub user_id: String,
    /// Jellyfin display name.
    pub user_name: String,
    /// User-scoped access token.
    pub access_token: String,
}

impl std::fmt::Debug for JellyfinSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JellyfinSession")
            .field("user_id", &self.user_id)
            .field("user_name", &self.user_name)
            .finish_non_exhaustive()
    }
}

/// What seeds a Jellyfin instant mix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MixSeed {
    /// An item id (`/Items/{id}/InstantMix`).
    Item(String),
    /// An artist id (`/Artists/{id}/InstantMix`).
    Artist(String),
    /// A genre name (`/MusicGenres/{genre}/InstantMix`).
    Genre(String),
}

impl JellyfinAdapter {
    /// Build a client for one server. Empty base URL or key reads as
    /// unconfigured and every call fails with [`AdapterError::NotConfigured`].
    /// Kept for the adapter tests; the app builds clients through
    /// [`ConnectionResolver::client`](super::connections::ConnectionResolver::client).
    pub fn new(
        client: reqwest::Client,
        base_url: String,
        api_key: String,
        user_id: String,
    ) -> Self {
        Self::over(
            RemoteHttp::new(client, SourceName::Jellyfin, None),
            base_url,
            api_key,
            user_id,
        )
    }

    /// The same, over a configured HTTP layer.
    pub(crate) fn over(
        http: RemoteHttp,
        base_url: String,
        api_key: String,
        user_id: String,
    ) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key,
            user_id,
        }
    }

    /// True when a base URL and key are present.
    pub fn is_configured(&self) -> bool {
        !self.base_url.is_empty() && !self.api_key.is_empty()
    }

    /// Connectivity probe against `/System/Info`. Returns the server version
    /// label on success.
    pub async fn validate_connection(&self) -> Result<String, AdapterError> {
        let info: Option<SystemInfo> = self.get("/System/Info", &[]).await?;
        let info =
            info.ok_or_else(|| AdapterError::Api("Jellyfin has no system info".to_owned()))?;
        Ok(format!(
            "Connected to {} (v{})",
            info.server_name.as_deref().unwrap_or("Unknown"),
            info.version.as_deref().unwrap_or("Unknown")
        ))
    }

    /// The token's own user (`/Users/Me`), which any signed-in user may
    /// read. A token tied to no user answers 400.
    pub async fn current_user(&self) -> Result<(), AdapterError> {
        let user: Option<AuthenticatedUser> = self.get("/Users/Me", &[]).await?;
        user.map(drop)
            .ok_or_else(|| AdapterError::Api("Jellyfin has no current user".to_owned()))
    }

    /// The server's users as `(id, name)`, for the admin's user picker.
    pub async fn users(&self) -> Result<Vec<(String, String)>, AdapterError> {
        let users: Option<Vec<AuthenticatedUser>> = self.get("/Users", &[]).await?;
        Ok(users
            .unwrap_or_default()
            .into_iter()
            .filter(|user| !user.id.is_empty())
            .map(|user| (user.id, user.name.unwrap_or_default()))
            .collect())
    }

    /// Hub highlights. Sections fail open to empty: Jellyfin sections are
    /// cheap and independent, so partial failure is normal.
    pub async fn hub(&self) -> Result<HubView, AdapterError> {
        self.require_configured()?;
        let preview_browse = AlbumBrowse {
            limit: 12,
            ..AlbumBrowse::default()
        };
        let (stats, recent, added, favorites, top_artists, preview, genres) = tokio::join!(
            self.stats(),
            self.recent(20),
            self.recently_added(20),
            self.favorites(50),
            self.most_played_artists(10),
            self.albums(&preview_browse),
            self.genres(),
        );
        Ok(HubView {
            source: SourceName::Jellyfin,
            stats: stats.ok(),
            recently_played: recent.unwrap_or_default(),
            recently_added: added.unwrap_or_default(),
            favorites: favorites.map(|view| view.albums).unwrap_or_default(),
            favorite_artists: Vec::new(),
            most_played_artists: top_artists.unwrap_or_default(),
            all_albums_preview: preview.map(|page| page.items).unwrap_or_default(),
            genres: genres.unwrap_or_default(),
        })
    }

    /// Library totals via three `limit=0` count queries.
    pub async fn stats(&self) -> Result<StatsView, AdapterError> {
        self.require_configured()?;
        let mut totals = [0_i64; 3];
        for (item_type, slot) in ["MusicAlbum", "MusicArtist", "Audio"]
            .into_iter()
            .zip(totals.iter_mut())
        {
            let query = params(&[
                ("includeItemTypes", item_type),
                ("recursive", "true"),
                ("limit", "0"),
            ]);
            *slot = self
                .items("/Items", &query)
                .await?
                .total_record_count
                .unwrap_or(0);
        }
        Ok(StatsView {
            total_albums: totals[0],
            total_artists: totals[1],
            total_tracks: totals[2],
        })
    }

    /// Trade a Jellyfin username and password for a user session via
    /// `POST /Users/AuthenticateByName`.
    /// 401 and 403 read as a rejected login; the password is not kept.
    pub async fn authenticate_by_name(
        client: &reqwest::Client,
        base_url: &str,
        device_id: &str,
        username: &str,
        password: &str,
    ) -> Result<JellyfinSession, AdapterError> {
        let base_url = base_url.trim_end_matches('/');
        if base_url.is_empty() {
            return Err(AdapterError::NotConfigured);
        }
        let header = format!(
            "MediaBrowser Client=\"DroppedNeedle\", Device=\"DroppedNeedle\", DeviceId=\"{device_id}\", Version=\"1.4.0\""
        );
        let endpoint = "/Users/AuthenticateByName";
        let http = RemoteHttp::new(client.clone(), SourceName::Jellyfin, None);
        let request = client
            .post(RemoteHttp::url(base_url, endpoint)?)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("Authorization", header)
            .body(serde_json::json!({ "Username": username, "Pw": password }).to_string());
        let result: AuthenticationResult = http.send(endpoint, request).await?.json().await?;
        if result.user.id.is_empty() || result.access_token.is_empty() {
            return Err(AdapterError::Api(
                "Jellyfin returned incomplete auth data".to_owned(),
            ));
        }
        Ok(JellyfinSession {
            user_name: result.user.name.unwrap_or_else(|| username.to_owned()),
            user_id: result.user.id,
            access_token: result.access_token,
        })
    }

    /// Rescan every library: `POST /Library/Refresh`, signed with the
    /// `MediaBrowser` header. Verified against a throwaway Jellyfin
    /// 10.10.6 (2026-10-29): 204 with an empty body for an API key, 401
    /// with no or a wrong key, 405 for GET. That version also took the key
    /// in the legacy Emby header; 10.11 reads that one only while
    /// `EnableLegacyAuthorization` is on, and 12.0 turns it off on every
    /// server.
    pub async fn refresh_library(&self) -> Result<(), AdapterError> {
        self.require_configured()?;
        let endpoint = "/Library/Refresh";
        let request = self
            .http
            .client()
            .post(RemoteHttp::url(&self.base_url, endpoint)?)
            .header("Authorization", self.auth_header());
        self.http
            .send(endpoint, request)
            .await?
            .acknowledged()
            .await
    }

    pub(super) fn require_configured(&self) -> Result<(), AdapterError> {
        if self.is_configured() {
            Ok(())
        } else {
            Err(AdapterError::NotConfigured)
        }
    }

    pub(super) fn paged_params(&self, limit: i64, offset: i64) -> Params {
        vec![
            ("limit".to_owned(), limit.to_string()),
            ("startIndex".to_owned(), offset.to_string()),
        ]
    }

    /// An item list; a 404 or empty answer reads as an empty page.
    pub(super) async fn items(
        &self,
        endpoint: &str,
        query: &[(String, String)],
    ) -> Result<ItemPage, AdapterError> {
        let page: Option<ItemPage> = self.get(endpoint, query).await?;
        Ok(page.unwrap_or(ItemPage {
            items: Vec::new(),
            total_record_count: Some(0),
        }))
    }

    /// Search hints; a 404 or empty answer reads as no hints.
    pub(super) async fn hints(
        &self,
        query: &[(String, String)],
    ) -> Result<Vec<Item>, AdapterError> {
        let hints: Option<SearchHints> = self.get("/Search/Hints", query).await?;
        Ok(hints.map(|hints| hints.search_hints).unwrap_or_default())
    }

    /// GET a JSON endpoint and decode it. 404, 204 and an empty body map to
    /// `None`; 401/403 map to auth failure; an undecodable body is an
    /// upstream error.
    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        query: &[(String, String)],
    ) -> Result<Option<T>, AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let mut query: Params = query.to_vec();
        if !self.user_id.is_empty() && !query.iter().any(|(key, _)| key == "userId") {
            query.push(("userId".to_owned(), self.user_id.clone()));
        }
        let request = self
            .http
            .client()
            .get(RemoteHttp::url(&self.base_url, endpoint)?)
            .header("Accept", "application/json")
            .header("Authorization", self.auth_header())
            .query(&query);
        let answer = self.http.send(endpoint, request).await?;
        let status = answer.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let bytes = answer.body().await?;
        if bytes.is_empty() {
            return Ok(None);
        }
        super::transport::decode(SourceName::Jellyfin, endpoint, &bytes).map(Some)
    }

    /// POST a JSON body, discarding the response. Used only for session
    /// reports; any non-2xx is an API error.
    pub(super) async fn post_json(&self, endpoint: &str, body: String) -> Result<(), AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let request = self
            .http
            .client()
            .post(RemoteHttp::url(&self.base_url, endpoint)?)
            .header("Content-Type", "application/json")
            .header("Authorization", self.auth_header())
            .body(body);
        self.http.send(endpoint, request).await?.done()
    }

    /// GET image bytes, read under the image size cap. Any non-200 is an
    /// API error; a missing content type falls back to
    /// `fallback_content_type`.
    pub(super) async fn image(
        &self,
        endpoint: &str,
        query: &[(String, String)],
        fallback_content_type: &str,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        if !self.is_configured() {
            return Err(AdapterError::NotConfigured);
        }
        let request = self
            .http
            .client()
            .get(RemoteHttp::url(&self.base_url, endpoint)?)
            .header("Authorization", self.auth_header())
            .query(query);
        self.http
            .send(endpoint, request)
            .await?
            .image(fallback_content_type)
            .await
    }

    pub(super) fn auth_header(&self) -> String {
        format!("MediaBrowser Token=\"{}\"", self.api_key)
    }
}

pub(super) fn page_of<T>(page: ItemPage, map: impl Fn(&Item) -> T) -> RemotePage<T> {
    let items: Vec<T> = page.items.iter().map(map).collect();
    let total = page.total_record_count.unwrap_or(items.len() as i64);
    RemotePage { items, total }
}

pub(super) fn album_view(item: &Item) -> AlbumView {
    AlbumView {
        source: SourceName::Jellyfin,
        image_url: image_url_for(&item.id, item.primary_tag()),
        id: item.id.clone(),
        title: item.name.clone().unwrap_or_else(|| "Unknown".to_owned()),
        artist_name: artist_name(item).unwrap_or_default(),
        artist_id: item.artist_items.first().map(|artist| artist.id.clone()),
        year: item
            .production_year
            .and_then(|year| i32::try_from(year).ok()),
        genre: None,
        track_count: item.child_count.and_then(|count| i32::try_from(count).ok()),
        release_mbid: item.provider("MusicBrainzAlbum"),
        release_group_mbid: item.provider("MusicBrainzReleaseGroup"),
        artist_mbid: item.provider("MusicBrainzArtist"),
    }
}

pub(super) fn artist_view(item: &Item) -> ArtistView {
    ArtistView {
        source: SourceName::Jellyfin,
        image_url: image_url_for(&item.id, item.primary_tag()),
        id: item.id.clone(),
        name: item.name.clone().unwrap_or_else(|| "Unknown".to_owned()),
        album_count: item.album_count.and_then(|count| i32::try_from(count).ok()),
        artist_mbid: item.provider("MusicBrainzArtist"),
    }
}

pub(super) fn track_view(item: &Item) -> TrackView {
    let album_art = item
        .album_id
        .as_deref()
        .zip(item.album_primary_image_tag.as_deref())
        .filter(|_| item.primary_tag().is_none());
    let image_url = match album_art {
        Some((album_id, tag)) => image_url_for(album_id, Some(tag)),
        None => image_url_for(&item.id, item.primary_tag()),
    };
    TrackView {
        source: SourceName::Jellyfin,
        image_url,
        id: item.id.clone(),
        title: item.name.clone().unwrap_or_else(|| "Unknown".to_owned()),
        album_name: item.album.clone().unwrap_or_default(),
        album_id: item.album_id.clone(),
        artist_name: artist_name(item).unwrap_or_default(),
        artist_id: item.artist_items.first().map(|artist| artist.id.clone()),
        track_number: item
            .index_number
            .and_then(|number| i32::try_from(number).ok()),
        disc_number: item
            .parent_index_number
            .and_then(|number| i32::try_from(number).ok()),
        duration_secs: item.run_time_ticks.map(|ticks| ticks / 10_000_000),
        year: item
            .production_year
            .and_then(|year| i32::try_from(year).ok()),
        // `MusicBrainzTrack` is the release track id, not the recording. Not
        // yet checked against a running Jellyfin.
        recording_mbid: item.provider("MusicBrainzRecording"),
        part_key: None,
        format: audio_format(
            item.media_streams
                .iter()
                .find(|stream| stream.kind.as_deref() == Some("Audio"))
                .and_then(|stream| stream.codec.as_deref()),
            item.container.as_deref(),
        ),
        bit_depth: item
            .media_streams
            .iter()
            .find(|stream| stream.kind.as_deref() == Some("Audio"))
            .and_then(|stream| stream.bit_depth)
            .filter(|&b| b > 0),
    }
}

/// First linked artist name, else the album artist.
fn artist_name(item: &Item) -> Option<String> {
    item.artist_items
        .first()
        .and_then(|artist| artist.name.clone())
        .or_else(|| item.album_artist.clone())
}

/// The image address the browser asks for. Only an id the image route
/// would accept gets one, so a server's id cannot steer the browser to
/// another path of the app. A tag of any other shape is left off: it only
/// keys the browser's cache.
pub(super) fn image_url_for(id: &str, tag: Option<&str>) -> Option<String> {
    let id = request_id(id).ok()?;
    let mut url = format!("/api/v3/remotes/jellyfin/images/{id}");
    if let Some(tag) = tag.and_then(|tag| request_id(tag).ok()) {
        url.push_str("?tag=");
        url.push_str(tag);
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::{Item, ItemPage, image_url_for, track_view};

    fn recorded(name: &str) -> serde_json::Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/reference/compat/jellyfin-10.10.6")
            .join(name);
        let text = std::fs::read_to_string(path).expect("the recording reads");
        serde_json::from_str::<serde_json::Value>(&text).expect("the recording is json")["body"]
            .clone()
    }

    /// Jellyfin 10.10.6's own answers: the container alone names FLAC and
    /// MP3, an MP4 file without its streams stays `m4a`, and the audio
    /// stream's codec names the format when the read asked for streams.
    #[test]
    fn recorded_tracks_carry_their_format() {
        let page: ItemPage = serde_json::from_value(recorded("items.tracks.json")).unwrap();
        let formats: Vec<_> = page
            .items
            .iter()
            .map(|item| (item.name.clone().unwrap(), track_view(item).format))
            .collect();
        for (name, format) in [("Airbag", "flac"), ("One", "mp3"), ("Teardrop", "m4a")] {
            assert!(
                formats.contains(&(name.to_owned(), Some(format.to_owned()))),
                "{name}: {formats:?}"
            );
        }

        let mut item = recorded("item.track.json");
        let track: Item = serde_json::from_value(item.clone()).unwrap();
        assert_eq!(track_view(&track).format.as_deref(), Some("flac"));
        // The same answer for an ALAC file in MP4, as ffprobe names it.
        item["Container"] = "mov,mp4,m4a,3gp,3g2,mj2".into();
        item["MediaStreams"][0]["Codec"] = "alac".into();
        let track: Item = serde_json::from_value(item).unwrap();
        assert_eq!(track_view(&track).format.as_deref(), Some("alac"));
    }

    #[test]
    fn image_addresses_need_a_plain_id_and_tag() {
        for hostile in ["../../settings", "al-1?size=1", "al-1/../x", ""] {
            assert_eq!(image_url_for(hostile, None), None, "{hostile:?}");
        }
        assert_eq!(
            image_url_for("al-1", Some("abc&x=../y")).as_deref(),
            Some("/api/v3/remotes/jellyfin/images/al-1")
        );
        assert_eq!(
            image_url_for("al-1", Some("abc123")).as_deref(),
            Some("/api/v3/remotes/jellyfin/images/al-1?tag=abc123")
        );
    }
}
