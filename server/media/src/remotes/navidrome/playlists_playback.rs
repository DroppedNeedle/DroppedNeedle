//! Navidrome playlists, info/lyrics, sessions, streaming, scrobbling, and cover art.

use super::super::models::{
    HistoryPage, InfoView, LyricLine, LyricsView, PlaylistDetail, PlaylistSummary, SessionView,
    SessionsView, SourceName, TrackView,
};
use super::super::navidrome_models::Playlist;
use super::super::shared::params;
use super::super::source::AdapterError;
use super::super::transport::{RemoteHttp, request_id};
use super::{NavidromeAdapter, artist_view, auth_params, cover_url, songs, track_view};

impl NavidromeAdapter {
    /// Playlists via `getPlaylists`.
    pub async fn playlists(&self) -> Result<Vec<PlaylistSummary>, AdapterError> {
        self.require_configured()?;
        let body = self.unscoped_request("/rest/getPlaylists", &[]).await?;
        Ok(body
            .playlists
            .unwrap_or_default()
            .playlist
            .iter()
            .map(|playlist| playlist_summary(playlist, &self.username))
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
            playlist: playlist_summary(&playlist, &self.username),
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
                    // getNowPlaying reports only whole minutes since the play
                    // started.
                    progress_ms: minutes_ago.saturating_mul(60_000).min(duration_ms).max(0),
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
            .map_err(super::super::transport::transport)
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

fn playlist_summary(playlist: &Playlist, username: &str) -> PlaylistSummary {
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
        is_smart: playlist.is_smart(username),
        is_imported: false,
    }
}
