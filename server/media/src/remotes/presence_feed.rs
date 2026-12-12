//! Media-backed inputs for the jobs loops: the now-playing feed over the
//! live presence registry, the Jellyfin/Navidrome/Plex session pollers and
//! the MBID warmups.
//!
//! The pollers read sessions through the admin's shared accounts, with the
//! configured server credentials, so a source counts as enabled
//! exactly when the admin configured it with a credential. Settings are
//! re-read on every cycle.

use std::sync::Arc;

use super::connections::{ConnectionResolver, Reads, ResolvedConnection};
use super::models::{SessionView, SourceName};
use super::source::RemoteHandle;
use super::warmup::{MbidIndex, Warmups};
use crate::playback::presence::PresenceRegistry;
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::presence::{
    PresenceSession, PresenceSources, PresenceStore, SourceStatus,
};

/// What the media bundle hands the jobs bundle.
#[derive(Clone)]
pub struct MediaJobs {
    presence: PresenceRegistry,
    resolver: Arc<ConnectionResolver>,
    http: reqwest::Client,
    index: MbidIndex,
}

impl MediaJobs {
    /// Inputs over the live presence registry the playback routes write,
    /// the shared connection resolver (admin servers and their shared
    /// accounts), the outbound client and the MBID index the warmups fill.
    pub fn new(
        presence: PresenceRegistry,
        resolver: Arc<ConnectionResolver>,
        http: reqwest::Client,
        index: MbidIndex,
    ) -> Self {
        Self {
            presence,
            resolver,
            http,
            index,
        }
    }

    /// The MBID warmup passes over the shared accounts.
    pub fn warmups(&self) -> Warmups {
        Warmups::new(self.http.clone(), self.resolver.clone(), self.index.clone())
    }

    /// The now-playing feed over the registry.
    pub fn feed(&self) -> RegistryFeed {
        RegistryFeed {
            registry: self.presence.clone(),
        }
    }

    /// The upstream session pollers.
    pub fn pollers(&self) -> RemoteSessionPollers {
        RemoteSessionPollers {
            resolver: self.resolver.clone(),
            http: self.http.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Presence
// ---------------------------------------------------------------------------

/// The presence store the loop sweeps and reconciles: the same registry
/// `GET /now-playing` and compat `getNowPlaying` read.
#[derive(Clone)]
pub struct RegistryFeed {
    registry: PresenceRegistry,
}

impl PresenceStore for RegistryFeed {
    fn sweep(&self) -> BoxFuture<'_, ()> {
        self.registry.sweep();
        Box::pin(async {})
    }

    fn reconcile(&self, source: &str, sessions: Vec<PresenceSession>) -> BoxFuture<'_, ()> {
        self.registry.reconcile_source(source, sessions);
        Box::pin(async {})
    }

    fn has_watchers(&self) -> bool {
        self.registry.has_watchers()
    }

    fn watcher_arrivals(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        Some(self.registry.watcher_arrivals())
    }
}

/// Session polling over the admin's shared accounts.
#[derive(Clone)]
pub struct RemoteSessionPollers {
    resolver: Arc<ConnectionResolver>,
    http: reqwest::Client,
}

impl RemoteSessionPollers {
    fn resolve(&self, source: SourceName) -> Result<ResolvedConnection, String> {
        self.resolver
            .resolve_shared(source)
            .map_err(|error| error.to_string())
    }

    fn handle(&self, source: SourceName) -> Result<RemoteHandle, String> {
        let resolved = self.resolve(source)?;
        Ok(self
            .resolver
            .client(&self.http, resolved, Reads::Background))
    }

    async fn poll(&self, source: SourceName) -> Result<Vec<PresenceSession>, String> {
        let handle = self.handle(source)?;
        let view = handle.sessions().await.map_err(|error| error.to_string())?;
        Ok(view
            .sessions
            .into_iter()
            .filter_map(|session| presence_session(source, session))
            .collect())
    }
}

/// One upstream session in feed shape. Sessions without a track title are
/// skipped.
fn presence_session(source: SourceName, session: SessionView) -> Option<PresenceSession> {
    if session.track_title.is_empty() {
        return None;
    }
    Some(PresenceSession {
        key: format!("{}:{}", source.as_str(), session.session_id),
        user_name: session.user_name,
        device_name: session.device_name,
        track_name: session.track_title,
        artist_name: session.artist_name,
        album_name: Some(session.album_name).filter(|name| !name.is_empty()),
        cover_url: session.image_url.unwrap_or_default(),
        is_paused: session.is_paused,
        progress_ms: session.progress_ms,
        duration_ms: session.duration_ms,
    })
}

impl PresenceSources for RemoteSessionPollers {
    fn status(&self) -> BoxFuture<'_, SourceStatus> {
        let enabled = |source| self.resolve(source).is_ok();
        let status = SourceStatus {
            jellyfin: enabled(SourceName::Jellyfin),
            navidrome: enabled(SourceName::Navidrome),
            plex: enabled(SourceName::Plex),
        };
        Box::pin(async move { status })
    }

    fn poll_jellyfin(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>> {
        Box::pin(self.poll(SourceName::Jellyfin))
    }

    fn poll_navidrome(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>> {
        Box::pin(self.poll(SourceName::Navidrome))
    }

    fn poll_plex(&self) -> BoxFuture<'_, Result<Vec<PresenceSession>, String>> {
        Box::pin(self.poll(SourceName::Plex))
    }
}
