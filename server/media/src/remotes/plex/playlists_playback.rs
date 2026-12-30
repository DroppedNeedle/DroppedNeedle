//! Plex playlists, sessions, history, streaming, timeline reports, and server token probes.

use droppedneedle_auth::federated::FederatedError;
use droppedneedle_auth::federated::plex::PlexServerIdentity;
use droppedneedle_auth::federated::settings::InstallIds;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::PlexConnection;
use droppedneedle_providers::plextv::{self, PlexTvClient};
use droppedneedle_providers::{ProviderError, RequestPriority};

use super::super::connections::{
    ConnectionResolver, PlexServerTokens, ResolvedConnection, ServerSettings,
};
use super::super::models::{
    HistoryEntry, HistoryPage, InfoView, LyricsView, PlaylistDetail, PlaylistSummary, SessionView,
    SessionsView, SourceName, TrackView,
};
use super::super::plex_models::{Container, Metadata};
use super::super::shared::params;
use super::super::source::AdapterError;
use super::super::transport::request_id;
use super::{PlexAdapter, image_url, track_views};

impl PlexAdapter {
    /// Audio playlists.
    pub async fn playlists(&self) -> Result<Vec<PlaylistSummary>, AdapterError> {
        self.require_configured()?;
        let container = self.audio_playlists().await?;
        container.metadata.iter().map(playlist_summary).collect()
    }

    /// One playlist with its tracks. None is absence.
    pub async fn playlist_detail(&self, id: &str) -> Result<Option<PlaylistDetail>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let Some(summary) = self
            .playlists()
            .await?
            .into_iter()
            .find(|playlist| playlist.id == id)
        else {
            return Ok(None);
        };
        let container = self.request(&format!("/playlists/{id}/items"), &[]).await?;
        Ok(Some(PlaylistDetail {
            playlist: summary,
            tracks: track_views(container.metadata.iter())?,
        }))
    }

    /// Plex exposes no artist-info endpoint.
    pub async fn artist_info(&self, _id: &str) -> Result<InfoView, AdapterError> {
        Err(AdapterError::Unsupported(
            "Plex has no artist-info endpoint".to_owned(),
        ))
    }

    /// Plex exposes no album-info endpoint.
    pub async fn album_info(&self, _id: &str) -> Result<InfoView, AdapterError> {
        Err(AdapterError::Unsupported(
            "Plex has no album-info endpoint".to_owned(),
        ))
    }

    /// Plex exposes no lyrics endpoint.
    pub async fn lyrics(&self, _id: &str) -> Result<Option<LyricsView>, AdapterError> {
        Err(AdapterError::Unsupported(
            "Plex has no lyrics endpoint".to_owned(),
        ))
    }

    /// Plex exposes no top-songs endpoint.
    pub async fn top_songs(
        &self,
        _artist: &str,
        _limit: i64,
    ) -> Result<Vec<TrackView>, AdapterError> {
        Err(AdapterError::Unsupported(
            "Plex has no top-songs endpoint".to_owned(),
        ))
    }

    /// Plex exposes no similar-tracks endpoint.
    pub async fn similar(&self, _id: &str, _limit: i64) -> Result<Vec<TrackView>, AdapterError> {
        Err(AdapterError::Unsupported(
            "Plex has no similar-tracks endpoint".to_owned(),
        ))
    }

    /// Plex exposes no random/shuffle endpoint, so random-offset sampling
    /// would lie about pagination; explicit unsupported instead.
    pub async fn random(&self, _limit: i64, _genre: &str) -> Result<Vec<TrackView>, AdapterError> {
        Err(AdapterError::Unsupported(
            "Plex has no random-tracks endpoint".to_owned(),
        ))
    }

    /// Audio-only sessions from `/status/sessions`.
    pub async fn sessions(&self) -> Result<SessionsView, AdapterError> {
        self.require_configured()?;
        let container = self.request("/status/sessions", &[]).await?;
        let mut sessions = Vec::new();
        for track in &container.metadata {
            if track.kind.as_deref() != Some("track") {
                continue;
            }
            let session_id = track
                .session
                .as_ref()
                .and_then(|session| session.id.clone())
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    AdapterError::Api("Plex returned a session without an id".to_owned())
                })?;
            let player = track.player.clone().unwrap_or_default();
            let art = track
                .parent_rating_key
                .clone()
                .filter(|key| !key.is_empty())
                .or_else(|| track.rating_key.clone())
                .unwrap_or_default();
            sessions.push(SessionView {
                source: SourceName::Plex,
                session_id,
                user_name: track
                    .user
                    .as_ref()
                    .and_then(|user| user.title.clone())
                    .unwrap_or_default(),
                device_name: player.title.unwrap_or_default(),
                track_title: track.title.clone().unwrap_or_default(),
                artist_name: track.grandparent_title.clone().unwrap_or_default(),
                album_name: track.parent_title.clone().unwrap_or_default(),
                progress_ms: track.view_offset.unwrap_or(0),
                duration_ms: track.duration.unwrap_or(0),
                is_paused: player.state.as_deref() == Some("paused"),
                image_url: image_url(&art),
            });
        }
        Ok(SessionsView {
            source: SourceName::Plex,
            sessions,
        })
    }

    /// Audio-only listening history, newest first.
    pub async fn history(&self, limit: i64, offset: i64) -> Result<HistoryPage, AdapterError> {
        self.require_configured()?;
        let (limit, offset) = (limit.to_string(), offset.to_string());
        let container = self
            .request(
                "/status/sessions/history/all",
                &params(&[
                    ("X-Plex-Container-Start", &offset),
                    ("X-Plex-Container-Size", &limit),
                    ("sort", "viewedAt:desc"),
                ]),
            )
            .await?;
        let items: Vec<HistoryEntry> = container
            .metadata
            .iter()
            .filter(|item| item.kind.as_deref() == Some("track"))
            .map(|item| HistoryEntry {
                // A history row outlives a deleted track, so its key may be
                // gone; the row still counts.
                id: item.rating_key.clone().unwrap_or_default(),
                track_title: item.title.clone().unwrap_or_default(),
                artist_name: item.grandparent_title.clone().unwrap_or_default(),
                album_name: item.parent_title.clone().unwrap_or_default(),
                viewed_at: item.viewed_at.unwrap_or(0),
                duration_ms: item.duration.unwrap_or(0),
                device_name: item
                    .player
                    .as_ref()
                    .and_then(|player| player.title.clone())
                    .unwrap_or_default(),
            })
            .collect();
        let total = container.total_size.unwrap_or(items.len() as i64);
        Ok(HistoryPage {
            source: SourceName::Plex,
            items,
            total,
        })
    }

    /// Thumbnail bytes for a rating key.
    pub async fn image_bytes(
        &self,
        id: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let size = size.to_string();
        self.image(
            &format!("/library/metadata/{id}/thumb"),
            &params(&[("width", &size), ("height", &size)]),
            false,
            "image/jpeg",
        )
        .await
    }

    /// The direct audio request for one part key.
    /// A leading slash is added, and a key that is not a plain
    /// path under `/library/parts/` is rejected without any request. The
    /// caller sends it, by range when it seeks.
    pub fn audio_request(&self, part_key: &str) -> Result<reqwest::Request, AdapterError> {
        self.require_configured()?;
        let key = validated_part_key(part_key)?;
        let url = self.url(&key).map_err(|error| match error {
            AdapterError::NotFound => AdapterError::Unsupported("Invalid Plex part key".to_owned()),
            other => other,
        })?;
        self.http
            .client()
            .get(url)
            .headers(self.headers())
            .build()
            .map_err(super::super::transport::transport)
    }

    /// Playback-state report via `/:/timeline`: `state` is `playing`,
    /// `paused` or `stopped`, at `time_ms` into a track `duration_ms` long.
    /// The parameters follow python-plexapi's `updateTimeline`; no real
    /// Plex server was probed and the answer's shape is unrecorded, so it
    /// is read for its status only.
    pub async fn timeline(
        &self,
        rating_key: &str,
        state: &str,
        time_ms: i64,
        duration_ms: Option<i64>,
    ) -> Result<(), AdapterError> {
        self.require_configured()?;
        let rating_key = request_id(rating_key)?;
        let key = format!("/library/metadata/{rating_key}");
        let time = time_ms.to_string();
        let mut pairs = vec![
            ("ratingKey", rating_key),
            ("key", key.as_str()),
            ("state", state),
            ("time", time.as_str()),
            ("identifier", "com.plexapp.plugins.library"),
        ];
        let duration = duration_ms.map(|duration| duration.to_string());
        if let Some(duration) = &duration {
            pairs.push(("duration", duration.as_str()));
        }
        let endpoint = "/:/timeline";
        let request = self
            .http
            .client()
            .get(self.url(endpoint)?)
            .query(&params(&pairs))
            .headers(self.headers());
        self.http
            .send(endpoint, request)
            .await?
            .acknowledged()
            .await
    }

    /// Playlist composite bytes: the playlist's own `composite` path when
    /// present, else `/playlists/{id}/composite`.
    pub async fn playlist_cover_bytes(
        &self,
        id: &str,
        size: i64,
    ) -> Result<(Vec<u8>, String), AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let container = self.audio_playlists().await?;
        let composite = container
            .metadata
            .iter()
            .find(|playlist| playlist.rating_key.as_deref() == Some(id))
            .and_then(|playlist| playlist.composite.clone())
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| format!("/playlists/{id}/composite"));
        let composite = validated_cover_path(&composite)?;
        let size = size.to_string();
        self.image(
            composite,
            &params(&[("width", &size), ("height", &size)]),
            true,
            "image/jpeg",
        )
        .await
    }

    async fn audio_playlists(&self) -> Result<Container, AdapterError> {
        self.request("/playlists", &params(&[("playlistType", "audio")]))
            .await
    }
}

fn playlist_summary(playlist: &Metadata) -> Result<PlaylistSummary, AdapterError> {
    let id = playlist.rating_key()?.to_owned();
    Ok(PlaylistSummary {
        source: SourceName::Plex,
        image_url: request_id(&id)
            .ok()
            .map(|id| format!("/api/v3/remotes/plex/covers/playlists/{id}")),
        name: playlist.title.clone().unwrap_or_default(),
        track_count: playlist.leaf_count.unwrap_or(0),
        duration_secs: playlist.duration.map(|ms| ms / 1000).unwrap_or(0),
        is_smart: playlist.smart.unwrap_or(false),
        is_imported: false,
        id,
    })
}

/// The production [`PlexServerTokens`]: probe the admin's server with the
/// account token, then read the server's token from plex.tv.
#[derive(Debug, Clone)]
pub struct PlexTokenProbe {
    http: reqwest::Client,
    plextv: PlexTvClient,
}

impl PlexTokenProbe {
    /// A probe that asks the server over `http` and plex.tv through
    /// `plextv`.
    pub fn new(http: reqwest::Client, plextv: PlexTvClient) -> Self {
        Self { http, plextv }
    }
}

/// What a plex.tv failure means for the lookup: a refused account token is
/// a stale link, everything else a failed lookup.
fn lookup_failed(error: ProviderError) -> AdapterError {
    match error {
        ProviderError::Unauthorized { .. } | ProviderError::Forbidden { .. } => AdapterError::Auth,
        ProviderError::NotFound { .. } => AdapterError::NotFound,
        ProviderError::Transport { kind, .. } => AdapterError::Transport(kind.to_string()),
        other => AdapterError::Api(other.to_string()),
    }
}

impl PlexServerTokens for PlexTokenProbe {
    fn server_token<'a>(
        &'a self,
        server: &'a ServerSettings,
        auth_token: &'a str,
        priority: RequestPriority,
    ) -> super::super::source::BoxFuture<'a, Result<Option<String>, AdapterError>> {
        Box::pin(async move {
            let handle = ConnectionResolver::unsaved_client(
                &self.http,
                ResolvedConnection {
                    client_id: server.client_id.clone(),
                    ..ResolvedConnection::unsaved(
                        SourceName::Plex,
                        server.base_url.clone(),
                        auth_token.to_owned(),
                    )
                },
            );
            let probe = handle.plex("server token lookup")?;
            let Some(machine_id) = probe.machine_identifier().await? else {
                return Ok(None);
            };
            let devices = self
                .plextv
                .resources(auth_token, &server.client_id, priority)
                .await
                .map_err(lookup_failed)?;
            Ok(plextv::server_access_token(&devices, &machine_id))
        })
    }
}

/// The production [`PlexServerIdentity`]: the admin's saved Plex server,
/// asked for its machine id. Settings are read per call.
#[derive(Clone)]
pub struct ConfiguredPlexServer {
    http: reqwest::Client,
    settings: Live<PlexConnection>,
    ids: InstallIds,
}

impl ConfiguredPlexServer {
    /// Ask the server saved in `settings` over `http`, presenting this
    /// install's Plex client id from `ids`.
    pub fn new(http: reqwest::Client, settings: Live<PlexConnection>, ids: InstallIds) -> Self {
        Self {
            http,
            settings,
            ids,
        }
    }
}

impl PlexServerIdentity for ConfiguredPlexServer {
    fn machine_id(
        &self,
    ) -> super::super::source::BoxFuture<'_, Result<Option<String>, FederatedError>> {
        Box::pin(async move {
            let unreadable = || {
                FederatedError::ProviderUnavailable(
                    "Could not reach the configured Plex server".to_owned(),
                )
            };
            let section = self.settings.get().map_err(|error| {
                tracing::warn!(%error, "cannot read plex settings");
                unreadable()
            })?;
            // Only a missing server URL means "no server" (so link start can
            // answer 400). A configured server that cannot be read is an
            // error, and both login and link require a machine id.
            if section.plex_url.trim().is_empty() {
                return Ok(None);
            }
            let handle = ConnectionResolver::unsaved_client(
                &self.http,
                ResolvedConnection {
                    client_id: self.ids.plex_client_id(),
                    ..ResolvedConnection::unsaved(
                        SourceName::Plex,
                        section.plex_url.clone(),
                        section.plex_token.expose().to_owned(),
                    )
                },
            );
            let server = handle.plex("machine id").map_err(|_| unreadable())?;
            match server.machine_identifier().await {
                Ok(Some(machine_id)) => Ok(Some(machine_id)),
                Ok(None) => {
                    tracing::warn!("the Plex server did not name its machine id");
                    Err(unreadable())
                }
                Err(error) => {
                    tracing::warn!(%error, "could not read the Plex server machine id");
                    Err(unreadable())
                }
            }
        })
    }
}

/// The longest part key or cover path accepted. Real ones are well under
/// a hundred characters.
const MAX_PLEX_PATH_BYTES: usize = 512;

/// True for a plain path on the Plex server: a leading slash, then
/// segments of ASCII letters, digits, `.`, `-` and `_`, none of them
/// empty, `.` or `..`. A part key is `/library/parts/{id}/{time}/file.{ext}`
/// and a playlist cover is `/playlists/{id}/composite/{time}`, both
/// numeric apart from the words (the shapes the in-repo Plex mock serves;
/// not probed against a live server here). Neither has
/// a `%`, so none is allowed: the address parser reads `%2e%2e` as `..`
/// and would walk the request up to another Plex path. A query, a
/// fragment and a backslash are refused the same way.
fn plain_plex_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    path.len() <= MAX_PLEX_PATH_BYTES
        && rest.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        })
}

/// A playlist cover path as the server listed it, kept only when it is a
/// plain path on that server. It is joined onto the server's address, so
/// `@host/x` would make the real host a username and send the request,
/// Plex token and all, to `host`. Anything else is no image, without any
/// request.
fn validated_cover_path(raw: &str) -> Result<&str, AdapterError> {
    if !plain_plex_path(raw) {
        tracing::warn!(
            "plex listed a playlist cover path that is not a path, treating it as missing"
        );
        return Err(AdapterError::NotFound);
    }
    Ok(raw)
}

/// Validate a Plex part key, which comes from the listener's stream
/// address: a leading slash is added, and anything that is not a plain
/// path under `/library/parts/` is rejected without any request.
fn validated_part_key(raw: &str) -> Result<String, AdapterError> {
    let key = if raw.starts_with('/') {
        raw.to_owned()
    } else {
        format!("/{raw}")
    };
    if !plain_plex_path(&key) || !key.starts_with("/library/parts/") {
        return Err(AdapterError::Unsupported(
            "Invalid Plex part key".to_owned(),
        ));
    }
    Ok(key)
}
