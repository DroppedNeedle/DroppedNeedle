//! Jellyfin playlists, lyrics, mixes, sessions, streaming, playback reports, and play stats.

use super::super::jellyfin_models::{Item, Lyrics, PlaybackReport, Session};
use super::super::models::{
    ArtistView, HistoryPage, InfoView, LyricLine, LyricsView, PlaylistDetail, PlaylistSummary,
    SessionView, SessionsView, SourceName, TrackView,
};
use super::super::shared::params;
use super::super::source::{AdapterError, TrackBrowse};
use super::super::transport::{RemoteHttp, request_id};
use super::{JellyfinAdapter, MixSeed, TICKS_PER_MS, image_url_for, track_view};

/// One artist with the user's play data.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistPlays {
    /// The artist row.
    pub artist: ArtistView,
    /// The user's plays.
    pub play_count: i64,
    /// The user's last play (ISO 8601), when known.
    pub last_played: Option<String>,
}

impl JellyfinAdapter {
    /// Audio playlists.
    pub async fn playlists(&self) -> Result<Vec<PlaylistSummary>, AdapterError> {
        self.require_configured()?;
        let query = params(&[
            ("IncludeItemTypes", "Playlist"),
            ("MediaTypes", "Audio"),
            ("Recursive", "true"),
            ("Limit", "50"),
            ("SortBy", "SortName"),
            ("SortOrder", "Ascending"),
            ("Fields", "ChildCount,DateCreated"),
        ]);
        let page = self.items("/Items", &query).await?;
        Ok(page.items.iter().map(playlist_summary).collect())
    }

    /// One playlist with its Audio tracks. None is absence.
    pub async fn playlist_detail(&self, id: &str) -> Result<Option<PlaylistDetail>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let meta: Option<Item> = self
            .get(
                &format!("/Items/{id}"),
                &params(&[("Fields", "ChildCount,DateCreated,ProviderIds")]),
            )
            .await?;
        let Some(meta) = meta else {
            return Ok(None);
        };
        let query = params(&[
            ("Limit", "1000"),
            ("Fields", "ProviderIds,MediaStreams"),
            ("EnableUserData", "true"),
        ]);
        let page = self
            .items(&format!("/Playlists/{id}/Items"), &query)
            .await?;
        let tracks = page
            .items
            .iter()
            .filter(|item| item.kind.as_deref() == Some("Audio"))
            .map(track_view)
            .collect();
        Ok(Some(PlaylistDetail {
            playlist: playlist_summary(&meta),
            tracks,
        }))
    }

    /// Jellyfin exposes no artist-info endpoint.
    pub async fn artist_info(&self, _id: &str) -> Result<InfoView, AdapterError> {
        Err(AdapterError::Unsupported(
            "Jellyfin has no artist-info endpoint".to_owned(),
        ))
    }

    /// Jellyfin exposes no album-info endpoint.
    pub async fn album_info(&self, _id: &str) -> Result<InfoView, AdapterError> {
        Err(AdapterError::Unsupported(
            "Jellyfin has no album-info endpoint".to_owned(),
        ))
    }

    /// Lyrics via `/Audio/{id}/Lyrics` (LyricDto). None when the server has
    /// no lyrics for the item.
    pub async fn lyrics(&self, id: &str) -> Result<Option<LyricsView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let lyrics: Option<Lyrics> = self.get(&format!("/Audio/{id}/Lyrics"), &[]).await?;
        let raw = lyrics.map(|lyrics| lyrics.lyrics).unwrap_or_default();
        if raw.is_empty() {
            return Ok(None);
        }
        let lines: Vec<LyricLine> = raw
            .into_iter()
            .map(|line| LyricLine {
                text: line.text.unwrap_or_default(),
                start_ms: line.start.map(|ticks| ticks / TICKS_PER_MS),
            })
            .collect();
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let is_synced = lines.iter().any(|line| line.start_ms.is_some());
        Ok(Some(LyricsView {
            source: SourceName::Jellyfin,
            text,
            is_synced,
            lines,
        }))
    }

    /// Jellyfin exposes no top-songs endpoint; most-played lists cover it.
    pub async fn top_songs(
        &self,
        _artist: &str,
        _limit: i64,
    ) -> Result<Vec<TrackView>, AdapterError> {
        Err(AdapterError::Unsupported(
            "Jellyfin has no top-songs endpoint".to_owned(),
        ))
    }

    /// Random tracks via the Audio listing with `sortBy=Random` (a
    /// documented `ItemSortBy` value) plus the optional genre filter.
    pub async fn random(&self, limit: i64, genre: &str) -> Result<Vec<TrackView>, AdapterError> {
        let page = self
            .tracks(&TrackBrowse {
                limit,
                sort_by: "Random".to_owned(),
                genre: genre.to_owned(),
                ..TrackBrowse::default()
            })
            .await?;
        Ok(page.items)
    }

    /// Similar items via `/Items/{id}/Similar`: Audio rows map directly,
    /// album rows contribute their tracks, up to `limit` tracks.
    pub async fn similar(&self, id: &str, limit: i64) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let mut query = params(&[
            ("Fields", "ProviderIds,MediaStreams"),
            ("EnableUserData", "true"),
        ]);
        query.push(("Limit".to_owned(), limit.to_string()));
        let page = self.items(&format!("/Items/{id}/Similar"), &query).await?;
        let mut tracks = Vec::new();
        for item in &page.items {
            match item.kind.as_deref().unwrap_or("") {
                "Audio" => tracks.push(track_view(item)),
                "MusicAlbum" => tracks.append(&mut self.album_tracks(&item.id).await?),
                _ => {}
            }
            if tracks.len() as i64 >= limit {
                break;
            }
        }
        tracks.truncate(limit.max(0) as usize);
        Ok(tracks)
    }

    /// Instant mix for an item, artist, or genre. Quirk (v2): three routes, kept
    /// as they were; a genre name is percent-encoded as one path segment.
    pub async fn mix(&self, seed: &MixSeed, limit: i64) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let mut query = params(&[
            ("Fields", "ProviderIds,MediaStreams"),
            ("EnableUserData", "true"),
        ]);
        query.push(("Limit".to_owned(), limit.to_string()));
        let endpoint = match seed {
            MixSeed::Item(id) => format!("/Items/{}/InstantMix", request_id(id)?),
            MixSeed::Artist(id) => format!("/Artists/{}/InstantMix", request_id(id)?),
            MixSeed::Genre(name) => {
                let genre = genre_segment(name).ok_or(AdapterError::NotFound)?;
                format!("/MusicGenres/{genre}/InstantMix")
            }
        };
        let page = self.items(&endpoint, &query).await?;
        Ok(page.items.iter().map(track_view).collect())
    }

    /// Audio-only sessions with an active `NowPlayingItem`.
    pub async fn sessions(&self) -> Result<SessionsView, AdapterError> {
        self.require_configured()?;
        let raw: Option<Vec<Session>> = self.get("/Sessions", &[]).await?;
        let sessions = raw
            .unwrap_or_default()
            .into_iter()
            .filter_map(|session| {
                let item = session.now_playing_item.as_ref()?;
                if item.kind.as_deref() != Some("Audio") {
                    return None;
                }
                let artist_name = if item.artists.is_empty() {
                    item.album_artist.clone().unwrap_or_default()
                } else {
                    item.artists.join(", ")
                };
                let art = item
                    .album_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .unwrap_or(&item.id);
                let state = session.play_state.as_ref();
                Some(SessionView {
                    source: SourceName::Jellyfin,
                    session_id: session.id.clone(),
                    user_name: session.user_name.clone().unwrap_or_default(),
                    device_name: session
                        .device_name
                        .clone()
                        .filter(|name| !name.is_empty())
                        .or_else(|| session.client.clone())
                        .unwrap_or_default(),
                    track_title: item.name.clone().unwrap_or_default(),
                    artist_name,
                    album_name: item.album.clone().unwrap_or_default(),
                    progress_ms: state.and_then(|state| state.position_ticks).unwrap_or(0)
                        / TICKS_PER_MS,
                    duration_ms: item.run_time_ticks.unwrap_or(0) / TICKS_PER_MS,
                    is_paused: state.and_then(|state| state.is_paused).unwrap_or(false),
                    image_url: image_url_for(art, None),
                })
            })
            .collect();
        Ok(SessionsView {
            source: SourceName::Jellyfin,
            sessions,
        })
    }

    /// Jellyfin exposes no listening-history endpoint; `recent` covers recency.
    pub async fn history(&self, _limit: i64, _offset: i64) -> Result<HistoryPage, AdapterError> {
        Err(AdapterError::Unsupported(
            "Jellyfin has no listening-history endpoint".to_owned(),
        ))
    }

    /// Primary image bytes for any item.
    pub async fn image_bytes(
        &self,
        id: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let size = size.to_string();
        let query = params(&[("maxWidth", &size), ("maxHeight", &size), ("quality", "90")]);
        self.image(&format!("/Items/{id}/Images/Primary"), &query, "image/jpeg")
            .await
    }

    /// The direct audio request for one item (`/Audio/{id}/stream?static=true`,
    /// the direct landing, without the playback-info round
    /// trip; server-side transcode is not supported here). The caller
    /// sends it, by range when it seeks.
    pub fn audio_request(&self, id: &str) -> Result<reqwest::Request, AdapterError> {
        self.require_configured()?;
        let mut query = params(&[("static", "true")]);
        if !self.user_id.is_empty() {
            query.push(("userId".to_owned(), self.user_id.clone()));
        }
        let invalid = || AdapterError::Unsupported("Invalid Jellyfin audio id".to_owned());
        let id = request_id(id).map_err(|_| invalid())?;
        let url =
            RemoteHttp::url(&self.base_url, &format!("/Audio/{id}/stream")).map_err(|error| {
                match error {
                    AdapterError::NotFound => invalid(),
                    other => other,
                }
            })?;
        self.http
            .client()
            .get(url)
            .header("Authorization", self.auth_header())
            .query(&query)
            .build()
            .map_err(super::super::transport::transport)
    }

    /// Session report to `/Sessions/Playing`, `/Sessions/Playing/Progress`,
    /// or `/Sessions/Playing/Stopped`; the play
    /// session id is empty because this server never opens a playback session.
    pub async fn report_session(
        &self,
        endpoint: &str,
        item_id: &str,
        position_ticks: Option<i64>,
        is_paused: bool,
    ) -> Result<(), AdapterError> {
        self.require_configured()?;
        let body = PlaybackReport {
            item_id,
            play_session_id: "",
            can_seek: true,
            position_ticks,
            is_paused: endpoint.ends_with("/Progress").then_some(is_paused),
        };
        let body = serde_json::to_string(&body)
            .map_err(|_| AdapterError::Api("Jellyfin report body failed to render".to_owned()))?;
        self.post_json(endpoint, body).await
    }

    /// Playlist cover: the playlist's own primary image, which Jellyfin
    /// draws from its members' art. A member track usually has no image of
    /// its own, only its album's.
    pub async fn playlist_cover_bytes(
        &self,
        id: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        self.image_bytes(id, size).await
    }
}

fn playlist_summary(item: &Item) -> PlaylistSummary {
    PlaylistSummary {
        source: SourceName::Jellyfin,
        image_url: request_id(&item.id)
            .ok()
            .map(|id| format!("/api/v3/remotes/jellyfin/covers/playlists/{id}")),
        id: item.id.clone(),
        name: item.name.clone().unwrap_or_default(),
        track_count: item.child_count.unwrap_or(0),
        duration_secs: item
            .run_time_ticks
            .map(|ticks| ticks / 10_000_000)
            .unwrap_or(0),
        is_smart: false,
        is_imported: false,
    }
}

/// The longest genre name sent as a path segment.
const MAX_GENRE_BYTES: usize = 256;

/// A genre name as one percent-encoded path segment: `/`, `?`, `#` and
/// `%` in it cannot change the path or the query. A name that is a dot
/// segment, empty or over-long has no segment.
fn genre_segment(name: &str) -> Option<String> {
    if name.is_empty() || name.len() > MAX_GENRE_BYTES || matches!(name, "." | "..") {
        return None;
    }
    let mut holder = reqwest::Url::parse("http://genre.invalid/").ok()?;
    holder.path_segments_mut().ok()?.pop().push(name);
    let segment = holder.path().strip_prefix('/')?;
    (!segment.is_empty() && !segment.contains('/')).then(|| segment.to_owned())
}
