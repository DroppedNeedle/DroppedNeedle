//! Connection probes behind the verify endpoints.
//!
//! Every verify endpoint tests the submitted values, not the stored
//! config, so Test works before the first save and reflects edits. A
//! masked secret resolves to the stored one in the handler; these
//! probes only ever see concrete values. Verdicts carry the
//! reachable/bad-credential distinction in the body, never as a leaked
//! 5xx, and never echo the URL or host.
//!
//! Probes reuse the production clients (media adapters, slskd and
//! Usenet clients, the provider clients for MusicBrainz,
//! Last.fm, YouTube, Ticketmaster and Skiddle), so a passing verify means
//! the same code path the app uses can reach the upstream. The
//! [`VerifyProbes`] port keeps tests hermetic: HTTP tests run against
//! scripted fakes while the live probes prove themselves against
//! loopback stubs with explicit base URLs.

use std::sync::Arc;
use std::time::Duration;

use droppedneedle_acquire::usenet::queue::UsenetQueue;
use futures_util::future::BoxFuture;

use droppedneedle_auth::federated::settings::InstallIds;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_media::remotes::connections::{ConnectionResolver, ResolvedConnection};
use droppedneedle_media::remotes::models::SourceName;
use droppedneedle_media::remotes::source::RemoteHandle;
use droppedneedle_providers::lastfm::{self, LastFmClient, LastFmCredentials};
use droppedneedle_providers::musicbrainz::{MbSource, MusicBrainzClient};
use droppedneedle_providers::oidc::OidcClient;
use droppedneedle_providers::skiddle::SkiddleClient;
use droppedneedle_providers::ticketmaster::TicketmasterClient;
use droppedneedle_providers::youtube::YouTubeApi;
use droppedneedle_providers::{ProviderError, Providers, RequestPriority, TransportKind};

/// Per-probe HTTP budget, matching the v2 repositories. A provider whose
/// own deadline is longer (Ticketmaster's full event pages) is held to it
/// here too: an admin is waiting on the button.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Plain connection-test verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Human summary.
    pub message: String,
    /// The provider's own failure, when a provider call failed.
    pub error: Option<ProviderError>,
}

impl ProbeVerdict {
    /// Passing verdict.
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            valid: true,
            message: message.into(),
            error: None,
        }
    }

    /// Failing verdict.
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            valid: false,
            message: message.into(),
            error: None,
        }
    }

    /// Failing verdict from a provider call that failed with `error`.
    pub fn provider_failed(message: impl Into<String>, error: ProviderError) -> Self {
        Self {
            error: Some(error),
            ..Self::failed(message)
        }
    }
}

/// Jellyfin verdict, with the user list on success (for the admin
/// user picker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JellyfinVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Human summary.
    pub message: String,
    /// Server users as `(id, name)` (empty unless the probe passed).
    pub users: Vec<(String, String)>,
}

/// Plex verdict, with music libraries on success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Human summary.
    pub message: String,
    /// Music libraries as `(key, title)` (empty unless the probe passed).
    pub libraries: Vec<(String, String)>,
}

/// slskd verdict, with the reported server version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Server version, when known.
    pub version: Option<String>,
    /// Human summary.
    pub message: String,
}

/// Usenet client verdict (SABnzbd or NZBGet): version plus the category
/// picker, the client-side
/// completed dir, and the mount diagnosis over the submitted mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsenetClientVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Server version, when known.
    pub version: Option<String>,
    /// Human summary.
    pub message: String,
    /// Known categories.
    pub categories: Vec<String>,
    /// Client-side completed dir, when known.
    pub complete_dir: Option<String>,
    /// Mount diagnosis over the submitted mount, when diagnosed.
    pub diagnosis: Option<UsenetMountDiagnosis>,
}

/// Mount cross-check over the submitted downloads mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsenetMountDiagnosis {
    /// Whether the mount holds any file at all.
    pub mount_has_files: bool,
    /// Sampled completions locatable under the mount.
    pub resolvable_downloads: i64,
    /// Sample size.
    pub sampled_downloads: i64,
    /// Actionable guidance, when the mount looks wrong.
    pub mount_message: Option<String>,
}

/// Prowlarr verdict, with the server version and member count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProwlarrVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Server version, when known.
    pub version: Option<String>,
    /// Human summary.
    pub message: String,
    /// Enabled member indexers, when listed.
    pub indexer_count: Option<i64>,
}

/// Newznab caps verdict, with the audio-search flag and the homepage
/// suggestion when the URL was the site root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewznabVerdict {
    /// Whether the submitted values checked out.
    pub valid: bool,
    /// Server version, when known.
    pub version: Option<String>,
    /// Human summary.
    pub message: String,
    /// Whether structured music search is advertised.
    pub supports_audio_search: bool,
    /// Advertised category count.
    pub category_count: i64,
    /// One-click `/api` fix, when the submitted URL was the homepage.
    pub suggested_url: Option<String>,
}

/// Connection probes. Every method tests explicitly passed values;
/// services at a fixed address are reached through their provider
/// client, which knows where they live. All
/// failures are verdicts, never errors: only the Plex library listing
/// (a GET over stored config) fails the request.
pub trait VerifyProbes: Send + Sync {
    /// Jellyfin `/System/Info` plus the user list.
    fn jellyfin<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, JellyfinVerdict>;
    /// Navidrome Subsonic `ping`.
    fn navidrome<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, ProbeVerdict>;
    /// Plex `/` plus the music-library sections.
    fn plex<'a>(&'a self, url: &'a str, token: &'a str) -> BoxFuture<'a, PlexVerdict>;
    /// Plex music-library sections over stored config.
    fn plex_libraries<'a>(
        &'a self,
        url: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, String>>;
    /// Last.fm app key check: unsigned `auth.getToken` when only the key is
    /// given, or signed `auth.getSession` with an unissued token when both key
    /// and shared secret are given.
    fn lastfm<'a>(&'a self, key: &'a str, secret: &'a str) -> BoxFuture<'a, ProbeVerdict>;
    /// YouTube Data API key check.
    fn youtube<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict>;
    /// Ticketmaster Discovery key check.
    fn ticketmaster<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict>;
    /// Skiddle events key check.
    fn skiddle<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict>;
    /// slskd session health.
    fn slskd<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, VersionVerdict>;
    /// SABnzbd version plus categories, completed dir, and the mount
    /// diagnosis over the submitted mount.
    fn sabnzbd<'a>(
        &'a self,
        url: &'a str,
        key: &'a str,
        downloads_mount: &'a str,
    ) -> BoxFuture<'a, UsenetClientVerdict>;
    /// NZBGet version plus categories, destination dir, and the mount
    /// diagnosis over the submitted mount.
    fn nzbget<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a str,
        downloads_mount: &'a str,
    ) -> BoxFuture<'a, UsenetClientVerdict>;
    /// Prowlarr system status plus the member-indexer list.
    fn prowlarr<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, ProwlarrVerdict>;
    /// Newznab `t=caps`.
    fn newznab<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, NewznabVerdict>;
    /// MusicBrainz-compatible artist search against `source` (official,
    /// a mirror, or the pinned BrainzMash endpoint), sent through that
    /// source's own pacing.
    fn musicbrainz<'a>(&'a self, source: &'a MbSource) -> BoxFuture<'a, ProbeVerdict>;
    /// OIDC issuer discovery document.
    fn oidc<'a>(&'a self, issuer: &'a str) -> BoxFuture<'a, ProbeVerdict>;
}

/// Live probes over the factory's HTTP clients and the provider clients.
pub struct LiveProbes {
    /// The factory's client that follows a redirect only on the same host,
    /// for slskd, SABnzbd, Prowlarr, NZBGet and the media servers: their
    /// key, token or sign-in rides in a header or the query, which a
    /// redirect elsewhere would carry to another address.
    pub same_host: reqwest::Client,
    /// The factory's client that follows no redirect, which the SABnzbd
    /// and NZBGet clients fetch NZB links through.
    pub no_redirect: reqwest::Client,
    /// The factory's client that follows no redirect and reaches only
    /// public addresses, for those NZB links once a hop came from the
    /// internet.
    pub public_no_redirect: reqwest::Client,
    /// The MusicBrainz client, over the official, BrainzMash and mirror
    /// rows.
    pub musicbrainz: MusicBrainzClient,
    /// The Last.fm client.
    pub lastfm: LastFmClient,
    /// The YouTube Data API client.
    pub youtube: YouTubeApi,
    /// The Ticketmaster client.
    pub ticketmaster: TicketmasterClient,
    /// The Newznab indexers' clients.
    pub newznab: droppedneedle_providers::newznab::NewznabIndexers,
    /// The Skiddle client.
    pub skiddle: SkiddleClient,
    /// The OIDC client, which reads the issuer's discovery document.
    pub oidc: OidcClient,
    /// The install ids presented to Plex.
    install: InstallIds,
    /// Shared kernel clock for probe clients that require one.
    clock: Arc<dyn Clock>,
}

impl LiveProbes {
    /// Build over the client that follows a redirect only on the same
    /// host, the one that follows none, the one that reaches only public
    /// addresses and the providers' clients, presenting this install's
    /// stored Plex client id from `install`, as every other Plex call does.
    pub fn new(
        same_host: reqwest::Client,
        no_redirect: reqwest::Client,
        public_no_redirect: reqwest::Client,
        providers: &Providers,
        install: InstallIds,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            same_host,
            no_redirect,
            public_no_redirect,
            musicbrainz: providers.musicbrainz.clone(),
            lastfm: providers.lastfm.clone(),
            youtube: providers.youtube.clone(),
            ticketmaster: providers.ticketmaster.clone(),
            newznab: providers.newznab.clone(),
            skiddle: providers.skiddle.clone(),
            oidc: providers.oidc.clone(),
            install,
            clock,
        }
    }

    /// A client for submitted values, outside any user's read bound.
    fn client(&self, source: SourceName, url: &str, credential: &str) -> RemoteHandle {
        ConnectionResolver::unsaved_client(
            &self.same_host,
            ResolvedConnection::unsaved(source, url.to_owned(), credential.to_owned()),
        )
    }

    /// A Plex client for submitted values, presenting the stored client id.
    fn plex_client(&self, url: &str, token: &str) -> RemoteHandle {
        ConnectionResolver::unsaved_client(
            &self.same_host,
            ResolvedConnection {
                client_id: self.install.plex_client_id(),
                ..ResolvedConnection::unsaved(SourceName::Plex, url.to_owned(), token.to_owned())
            },
        )
    }
}

/// Require a usable service URL: non-blank, http(s), trailing slash
/// stripped. Anything else is a 400 naming the field.
pub fn require_service_url(url: &str, label: &str) -> Result<String, SettingsError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(SettingsError::InvalidInput {
            message: format!("{label} is required."),
        });
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(SettingsError::InvalidInput {
            message: format!("{label} must be an http(s) URL."),
        });
    }
    Ok(trimmed.trim_end_matches('/').to_owned())
}

/// The HTTP status behind a failed provider call, when it had one.
fn status_of(error: &ProviderError) -> Option<u16> {
    match error {
        ProviderError::Unauthorized { .. } | ProviderError::Rejected { .. } => Some(401),
        ProviderError::Forbidden { .. } | ProviderError::SubscriptionRequired { .. } => Some(403),
        ProviderError::NotFound { .. } => Some(404),
        ProviderError::RateLimited { .. } => Some(429),
        ProviderError::Unavailable { .. } => Some(503),
        ProviderError::BadRequest { status, .. }
        | ProviderError::Redirect { status, .. }
        | ProviderError::Server { status, .. } => Some(*status),
        ProviderError::Transport { .. }
        | ProviderError::Payload { .. }
        | ProviderError::Disabled { .. }
        | ProviderError::NotConfigured { .. }
        | ProviderError::Invalid { .. } => None,
    }
}

/// The verdict when `service` asked us to slow down, or its row still
/// rests after it did: the key may be fine, so say when to try again.
fn asked_to_wait(service: &str, error: &ProviderError) -> Option<String> {
    let ProviderError::RateLimited { retry_after, .. } = error else {
        return None;
    };
    Some(match retry_after {
        Some(wait) => {
            let minutes = wait.as_secs().div_ceil(60).max(1);
            let unit = if minutes == 1 { "minute" } else { "minutes" };
            format!("{service} asked us to wait; try again in about {minutes} {unit}.")
        }
        None => format!("{service} asked us to wait; try again shortly."),
    })
}

/// The YouTube verdict for a failed key check. Only the status or the
/// kind of transport failure is rendered, never the URL, which holds the
/// key.
fn youtube_failure(error: &ProviderError) -> String {
    if let Some(wait) = asked_to_wait("YouTube", error) {
        return wait;
    }
    match error {
        ProviderError::Unauthorized { .. } | ProviderError::BadRequest { .. } => {
            "The key was refused.".to_owned()
        }
        ProviderError::Disabled { .. } => "The daily quota is spent.".to_owned(),
        ProviderError::Forbidden { .. } => {
            "API key is invalid or YouTube Data API is not enabled.".to_owned()
        }
        ProviderError::Transport { kind, .. } => {
            let kind = match kind {
                TransportKind::Timeout => "timed out",
                TransportKind::Connect => "connection refused",
                TransportKind::Other => "request failed",
            };
            format!("Connection error: {kind}.")
        }
        ProviderError::Payload { .. } => "Connection error: unreadable response.".to_owned(),
        other => match status_of(other) {
            Some(status) => format!("Unexpected response: {status}."),
            None => "Connection error: request failed.".to_owned(),
        },
    }
}

/// The Last.fm verdict for a failed check, by Last.fm's error code where
/// it sent one. Nothing Last.fm wrote is echoed.
fn lastfm_failure(error: &ProviderError) -> String {
    if let Some(wait) = asked_to_wait("Last.fm", error) {
        return wait;
    }
    match error {
        ProviderError::Rejected { code, .. } => match *code {
            lastfm::ERROR_INVALID_KEY => "Last.fm says the API key is invalid.",
            lastfm::ERROR_INVALID_SIGNATURE => "The shared secret does not match the key.",
            lastfm::ERROR_SUSPENDED_KEY => "Last.fm has suspended this API key.",
            _ => "Last.fm refused the key.",
        }
        .to_owned(),
        ProviderError::SubscriptionRequired { .. } => {
            "Last.fm requires a Pro subscription for this check.".to_owned()
        }
        ProviderError::Unauthorized { .. } | ProviderError::Forbidden { .. } => {
            "Last.fm refused the key.".to_owned()
        }
        ProviderError::Transport { .. }
        | ProviderError::Unavailable { .. }
        | ProviderError::Server { .. } => "Could not reach Last.fm.".to_owned(),
        _ => "Last.fm answered in a way the check did not expect.".to_owned(),
    }
}

/// Map a media-adapter failure to a v2-shaped verdict message. The URL
/// is never echoed.
fn adapter_message(
    error: &droppedneedle_media::remotes::source::AdapterError,
    unconfigured: &str,
    auth: &str,
) -> String {
    use droppedneedle_media::remotes::source::AdapterError as Source;
    match error {
        Source::NotConfigured => unconfigured.to_owned(),
        Source::Auth => auth.to_owned(),
        Source::Api(detail) => format!("Connection failed: {detail}"),
        Source::NotFound => "Connection failed: the server has no such item.".to_owned(),
        Source::Unsupported(detail) => format!("Connection failed: {detail}"),
        Source::Transport(detail) => {
            // Classified, never rendered: the adapter detail embeds the
            // request URL, which must not ride in a verdict message.
            let lowered = detail.to_lowercase();
            if lowered.contains("timed out") || lowered.contains("timeout") {
                "Connection timed out - check URL.".to_owned()
            } else {
                "Could not connect - check URL and ensure server is running.".to_owned()
            }
        }
    }
}

impl VerifyProbes for LiveProbes {
    fn jellyfin<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, JellyfinVerdict> {
        Box::pin(async move {
            if url.trim().is_empty() || key.is_empty() {
                return JellyfinVerdict {
                    valid: false,
                    message: "Jellyfin URL or API key not configured.".to_owned(),
                    users: Vec::new(),
                };
            }
            let handle = self.client(SourceName::Jellyfin, url, key);
            let message = match handle.validate_connection().await {
                Ok(message) => message,
                Err(error) => {
                    return JellyfinVerdict {
                        valid: false,
                        message: adapter_message(
                            &error,
                            "Jellyfin URL or API key not configured.",
                            "Authentication failed - check API key.",
                        ),
                        users: Vec::new(),
                    };
                }
            };
            // The user list fails open: the connection verdict stands.
            let users = match handle.jellyfin("user list") {
                Ok(adapter) => adapter.users().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            JellyfinVerdict {
                valid: true,
                message,
                users,
            }
        })
    }

    fn navidrome<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            let handle = ConnectionResolver::unsaved_client(
                &self.same_host,
                ResolvedConnection {
                    username: username.to_owned(),
                    ..ResolvedConnection::unsaved(
                        SourceName::Navidrome,
                        url.to_owned(),
                        password.to_owned(),
                    )
                },
            );
            match handle.validate_connection().await {
                Ok(message) => ProbeVerdict::ok(message),
                Err(error) => ProbeVerdict::failed(adapter_message(
                    &error,
                    "Navidrome URL, username, or password not configured.",
                    "Authentication failed - check username and password.",
                )),
            }
        })
    }

    fn plex<'a>(&'a self, url: &'a str, token: &'a str) -> BoxFuture<'a, PlexVerdict> {
        Box::pin(async move {
            let handle = self.plex_client(url, token);
            let message = match handle.validate_connection().await {
                Ok(message) => message,
                Err(error) => {
                    return PlexVerdict {
                        valid: false,
                        message: adapter_message(
                            &error,
                            "Plex URL or token not configured.",
                            "Authentication failed - check your Plex token.",
                        ),
                        libraries: Vec::new(),
                    };
                }
            };
            // The library list fails open: the connection verdict stands.
            let libraries = match handle.plex("music libraries") {
                Ok(adapter) => adapter.music_libraries().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            PlexVerdict {
                valid: true,
                message,
                libraries,
            }
        })
    }

    fn plex_libraries<'a>(
        &'a self,
        url: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, String>> {
        Box::pin(async move {
            if url.trim().is_empty() || token.is_empty() {
                return Err("Plex is not configured.".to_owned());
            }
            let handle = self.plex_client(url, token);
            let libraries = match handle.plex("music libraries") {
                Ok(adapter) => adapter.music_libraries().await,
                Err(error) => Err(error),
            };
            libraries.map_err(|_| "Could not fetch libraries from Plex.".to_owned())
        })
    }

    fn lastfm<'a>(&'a self, key: &'a str, secret: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            let creds = LastFmCredentials {
                api_key: key.trim().to_owned(),
                shared_secret: secret.trim().to_owned(),
                ..LastFmCredentials::default()
            };
            if creds.api_key.is_empty() {
                return ProbeVerdict::failed("An API key is required.");
            }
            // An admin waits on the Test button. Both auth.getToken and
            // auth.getSession stay free on non-Pro keys (verified live
            // 2026-12-01).
            let priority = RequestPriority::UserInitiated;
            if creds.shared_secret.is_empty() {
                return match self.lastfm.check_api_key(&creds, priority).await {
                    Ok(()) => ProbeVerdict::failed("The API key works. Add the shared secret."),
                    Err(error) => ProbeVerdict::provider_failed(lastfm_failure(&error), error),
                };
            }
            match self.lastfm.verify_credentials(&creds, priority).await {
                Ok(()) => ProbeVerdict::ok("Connected to Last.fm for scrobbling."),
                Err(error) => ProbeVerdict::provider_failed(lastfm_failure(&error), error),
            }
        })
    }

    fn youtube<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            if key.trim().is_empty() {
                return ProbeVerdict::failed("An API key is required.");
            }
            // An admin waits on the Verify button.
            match self
                .youtube
                .check_key(key.trim(), RequestPriority::UserInitiated)
                .await
            {
                Ok(()) => ProbeVerdict::ok("YouTube API key is valid."),
                Err(error) => ProbeVerdict::failed(youtube_failure(&error)),
            }
        })
    }

    fn ticketmaster<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            if key.trim().is_empty() {
                return ProbeVerdict::failed("An API key is required.");
            }
            let checked = tokio::time::timeout(
                PROBE_TIMEOUT,
                self.ticketmaster
                    .check_key(key.trim(), RequestPriority::UserInitiated),
            )
            .await;
            match checked {
                Ok(Ok(())) => ProbeVerdict::ok("Connected to Ticketmaster."),
                Err(_) => ProbeVerdict::failed("Ticketmaster did not answer in time."),
                Ok(Err(error)) => {
                    ProbeVerdict::failed(asked_to_wait("Ticketmaster", &error).unwrap_or_else(
                        || "Ticketmaster rejected the key or is unreachable.".to_owned(),
                    ))
                }
            }
        })
    }

    fn skiddle<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            if key.trim().is_empty() {
                return ProbeVerdict::failed("An API key is required.");
            }
            let checked = tokio::time::timeout(
                PROBE_TIMEOUT,
                self.skiddle
                    .check_key(key.trim(), RequestPriority::UserInitiated),
            )
            .await;
            match checked {
                Ok(Ok(())) => ProbeVerdict::ok("Connected to Skiddle."),
                Err(_) => ProbeVerdict::failed("Skiddle did not answer in time."),
                Ok(Err(error)) => {
                    ProbeVerdict::failed(asked_to_wait("Skiddle", &error).unwrap_or_else(|| {
                        "Skiddle rejected the key or is unreachable.".to_owned()
                    }))
                }
            }
        })
    }

    fn slskd<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, VersionVerdict> {
        Box::pin(async move {
            use droppedneedle_acquire::slskd::{
                ReqwestSlskdHttp, SlskdClient, policy::DownloadPolicy as SlskdPolicy,
                repository::SlskdRepository,
            };
            // Paste whitespace is stripped before probing (the mask
            // itself is strip-identity) so a pasted key tests as typed.
            let key = key.trim();
            if url.trim().is_empty() || key.is_empty() {
                return VersionVerdict {
                    valid: false,
                    version: None,
                    message: "Download client URL or API key not configured.".to_owned(),
                };
            }
            let repo = SlskdRepository::new(
                SlskdClient::new(ReqwestSlskdHttp::new(self.same_host.clone(), url, key)),
                url,
                key,
                std::path::PathBuf::new(),
                SlskdPolicy::default(),
                self.clock.clone(),
            );
            let status = repo.health_check().await;
            VersionVerdict {
                valid: status.ok,
                version: status.version,
                message: status.message,
            }
        })
    }

    fn sabnzbd<'a>(
        &'a self,
        url: &'a str,
        key: &'a str,
        downloads_mount: &'a str,
    ) -> BoxFuture<'a, UsenetClientVerdict> {
        Box::pin(async move {
            use droppedneedle_acquire::usenet::{
                policy::UsenetPolicy,
                sabnzbd::{SabnzbdClient, SabnzbdQueue},
            };
            if url.trim().is_empty() || key.is_empty() {
                return UsenetClientVerdict {
                    valid: false,
                    version: None,
                    message: "SABnzbd URL or API key not configured.".to_owned(),
                    categories: Vec::new(),
                    complete_dir: None,
                    diagnosis: None,
                };
            }
            let policy = UsenetPolicy {
                poll_timeout: PROBE_TIMEOUT,
                ..UsenetPolicy::default()
            };
            let client = SabnzbdClient::new(
                self.same_host.clone(),
                self.no_redirect.clone(),
                self.public_no_redirect.clone(),
                url,
                key,
                1,
                Duration::from_secs(1),
            );
            let queue = SabnzbdQueue::new(
                client,
                url,
                key,
                std::path::PathBuf::from(downloads_mount),
                policy,
            );
            usenet_verdict(UsenetQueue::Sabnzbd(Arc::new(queue)), downloads_mount).await
        })
    }

    fn nzbget<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a str,
        downloads_mount: &'a str,
    ) -> BoxFuture<'a, UsenetClientVerdict> {
        Box::pin(async move {
            use droppedneedle_acquire::usenet::{
                nzbget::{NzbgetClient, NzbgetQueue},
                policy::UsenetPolicy,
            };
            if url.trim().is_empty() {
                return UsenetClientVerdict {
                    valid: false,
                    version: None,
                    message: "NZBGet URL not configured.".to_owned(),
                    categories: Vec::new(),
                    complete_dir: None,
                    diagnosis: None,
                };
            }
            let policy = UsenetPolicy {
                poll_timeout: PROBE_TIMEOUT,
                ..UsenetPolicy::default()
            };
            let client = NzbgetClient::new(
                self.same_host.clone(),
                self.no_redirect.clone(),
                self.public_no_redirect.clone(),
                url,
                username,
                password,
                1,
                Duration::from_secs(1),
            );
            let queue = NzbgetQueue::new(
                client,
                url,
                std::path::PathBuf::from(downloads_mount),
                policy,
            );
            usenet_verdict(UsenetQueue::Nzbget(Arc::new(queue)), downloads_mount).await
        })
    }

    fn prowlarr<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, ProwlarrVerdict> {
        Box::pin(async move {
            use droppedneedle_acquire::usenet::prowlarr::ProwlarrClient;
            if url.trim().is_empty() || key.is_empty() {
                return ProwlarrVerdict {
                    valid: false,
                    version: None,
                    message: "Prowlarr URL or API key not configured.".to_owned(),
                    indexer_count: None,
                };
            }
            let client = ProwlarrClient::new(self.same_host.clone(), url, key, "prowlarr");
            let status = match client.system_status(PROBE_TIMEOUT).await {
                Ok(status) => status,
                Err(error) => return prowlarr_failure(&error),
            };
            let indexers = match client.list_indexers(PROBE_TIMEOUT).await {
                Ok(indexers) => indexers,
                Err(error) => return prowlarr_failure(&error),
            };
            // Enabled rows only: disabled indexers are never searched, so
            // the raw list length would over-promise.
            let count = indexers.iter().filter(|indexer| indexer.enable).count() as i64;
            let version = status
                .map(|status| status.version)
                .filter(|version| !version.is_empty());
            let message = match &version {
                Some(version) => {
                    format!("Connected - Prowlarr v{version} with {count} enabled indexer(s).")
                }
                None => format!("Connected - {count} enabled indexer(s)."),
            };
            ProwlarrVerdict {
                valid: true,
                version,
                message,
                indexer_count: Some(count),
            }
        })
    }

    fn newznab<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, NewznabVerdict> {
        Box::pin(async move {
            if url.trim().is_empty() {
                return NewznabVerdict {
                    valid: false,
                    version: None,
                    message: "Indexer URL is required.".to_owned(),
                    supports_audio_search: false,
                    category_count: 0,
                    suggested_url: None,
                };
            }
            let url = url.trim().trim_end_matches('/').to_owned();
            // An admin waits on the Test Connection button.
            let client = self.newznab.client("", "", &url, key);
            let caps = match client.caps(RequestPriority::UserInitiated).await {
                Ok(caps) => caps,
                Err(error) => {
                    return newznab_failure(&self.newznab, &url, key, newznab_message(&error))
                        .await;
                }
            };
            // Well-formed but empty caps mean the URL answered something
            // other than a caps document (typically the site homepage):
            // not an endpoint.
            if caps_are_empty(&caps) {
                return newznab_failure(
                    &self.newznab,
                    &url,
                    key,
                    "The URL did not answer as a Newznab endpoint.",
                )
                .await;
            }
            let title = caps.server_title.clone().unwrap_or_default();
            let name = if title.is_empty() { "Indexer" } else { &title };
            let message = if caps.supports_audio_search {
                format!("{name} OK - structured music search.")
            } else {
                format!("{name} OK - text search (no audio-search).")
            };
            NewznabVerdict {
                valid: true,
                version: caps.server_version.clone(),
                message,
                supports_audio_search: caps.supports_audio_search,
                category_count: caps.categories.len() as i64,
                suggested_url: None,
            }
        })
    }

    fn musicbrainz<'a>(&'a self, source: &'a MbSource) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            // An admin waits on the Test Connection button.
            let checked = self
                .musicbrainz
                .fixed(source.clone(), RequestPriority::UserInitiated)
                .check_reachable()
                .await;
            match checked {
                Ok(()) => ProbeVerdict::ok("Connected to MusicBrainz."),
                Err(error) => ProbeVerdict::provider_failed(
                    asked_to_wait("MusicBrainz", &error)
                        .or_else(|| {
                            status_of(&error).map(|status| {
                                format!("MusicBrainz verification returned HTTP {status}.")
                            })
                        })
                        .unwrap_or_else(|| "Could not connect to MusicBrainz.".to_owned()),
                    error,
                ),
            }
        })
    }

    fn oidc<'a>(&'a self, issuer: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            let issuer = issuer.trim();
            if issuer.is_empty() {
                return ProbeVerdict::failed("Issuer URL is required.");
            }
            // Same transport rule the login applies, so Test fails early.
            if let Err(reason) =
                droppedneedle_auth::federated::transport::check_provider_url(issuer).await
            {
                return ProbeVerdict::failed(reason);
            }
            let Some(base) =
                droppedneedle_providers::web_address::web_address(issuer.trim_end_matches('/'))
            else {
                return ProbeVerdict::failed("Issuer URL is not a web address.");
            };
            let segments: Vec<&str> = droppedneedle_auth::federated::oidc::DISCOVERY_SUFFIX
                .split('/')
                .collect();
            let url = droppedneedle_auth::federated::endpoint(&base, &segments);
            // An admin waits on the Test button.
            let fetched = self
                .oidc
                .get_json::<serde_json::Value>(url.as_str(), None, RequestPriority::UserInitiated)
                .await;
            match fetched {
                Ok(doc) => {
                    let name = doc
                        .get("issuer")
                        .and_then(|value| value.as_str())
                        .unwrap_or(issuer);
                    ProbeVerdict::ok(format!("Connected to {name}."))
                }
                Err(error) => ProbeVerdict::failed(
                    asked_to_wait("The identity provider", &error)
                        .unwrap_or_else(|| "Failed to fetch OIDC discovery document.".to_owned()),
                ),
            }
        })
    }
}

/// Newznab failure mapping. A bare site URL is almost never the
/// endpoint: offer `<url>/api` when it answers as a real endpoint.
/// The URL is never echoed.
async fn newznab_failure(
    indexers: &droppedneedle_providers::newznab::NewznabIndexers,
    url: &str,
    key: &str,
    message: &str,
) -> NewznabVerdict {
    if let Some(suggestion) = api_path_suggestion(url)
        && reaches_newznab(indexers, &suggestion, key).await
    {
        return NewznabVerdict {
            valid: false,
            version: None,
            message: "That's the site's homepage, not the API endpoint.".to_owned(),
            supports_audio_search: false,
            category_count: 0,
            suggested_url: Some(suggestion),
        };
    }
    NewznabVerdict {
        valid: false,
        version: None,
        message: message.to_owned(),
        supports_audio_search: false,
        category_count: 0,
        suggested_url: None,
    }
}

/// Prowlarr failure mapping: auth and rate-limit verdicts name the
/// cause; anything else is a reachability verdict. The URL is never
/// echoed.
fn prowlarr_failure(error: &droppedneedle_acquire::client_error::ClientError) -> ProwlarrVerdict {
    use droppedneedle_acquire::client_error::ClientError as Source;
    let message = match error {
        Source::Auth { .. } => {
            "Prowlarr rejected the API key. Check the key in Prowlarr.".to_owned()
        }
        Source::RateLimited { .. } => {
            "Prowlarr rate-limited the test. Try again shortly.".to_owned()
        }
        Source::Redirected { .. } => {
            "Prowlarr answered with a redirect, which is not followed. Use the address Prowlarr answers on."
                .to_owned()
        }
        _ => "Couldn't reach Prowlarr. Check the URL and that Prowlarr is running.".to_owned(),
    };
    ProwlarrVerdict {
        valid: false,
        version: None,
        message,
        indexer_count: None,
    }
}

/// A bare site URL (no path) is almost never the Newznab endpoint: the
/// API lives at `/api`. Offer `<url>/api` only then.
fn api_path_suggestion(url: &str) -> Option<String> {
    let rest = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let path = rest.split('/').skip(1).collect::<Vec<_>>().join("/");
    if path.trim_matches('/').is_empty() {
        Some(format!("{}/api", url.trim_end_matches('/')))
    } else {
        None
    }
}

/// Did `url` answer as a real Newznab endpoint? Non-empty caps, an
/// auth error, or a rate limit all mean the API was reached; anything
/// else means the suggestion is wrong too.
async fn reaches_newznab(
    indexers: &droppedneedle_providers::newznab::NewznabIndexers,
    url: &str,
    key: &str,
) -> bool {
    use droppedneedle_providers::newznab::NewznabError;
    let client = indexers.client("", "", url, key);
    match client.caps(RequestPriority::UserInitiated).await {
        Ok(caps) => !caps_are_empty(&caps),
        Err(NewznabError::Provider(
            ProviderError::Unauthorized { .. }
            | ProviderError::Forbidden { .. }
            | ProviderError::RateLimited { .. },
        )) => true,
        Err(_) => false,
    }
}

/// What a failed indexer test tells the admin. The indexer's own text and
/// the URL are never echoed.
fn newznab_message(error: &droppedneedle_providers::newznab::NewznabError) -> &'static str {
    use droppedneedle_providers::newznab::NewznabError;
    match error {
        NewznabError::Provider(
            ProviderError::Unauthorized { .. } | ProviderError::Forbidden { .. },
        ) => "The indexer rejected the API key.",
        NewznabError::Provider(ProviderError::RateLimited { .. }) => {
            "The indexer is limiting requests. Try again later."
        }
        NewznabError::Provider(ProviderError::Transport { .. }) => {
            "Couldn't reach the indexer. Check the URL."
        }
        _ => "The URL did not answer as a Newznab endpoint.",
    }
}

/// Empty caps (no server, no searching, no categories) mean the URL
/// answered something other than a caps document.
fn caps_are_empty(caps: &droppedneedle_providers::newznab::NewznabCaps) -> bool {
    caps.server_title.is_none()
        && caps.server_version.is_none()
        && !caps.supports_audio_search
        && caps.categories.is_empty()
}

/// Check a submitted HIBP hash-list path: it must exist, start with a
/// `40-char-SHA1:count` line, and read cleanly. Pure filesystem work,
/// no network, so it lives outside the probe port.
pub fn check_hibp_file(path: &str) -> ProbeVerdict {
    use std::io::BufRead as _;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return ProbeVerdict::failed("No path provided.");
    }
    let file = match std::fs::File::open(trimmed) {
        Ok(file) => file,
        Err(_) => return ProbeVerdict::failed(format!("File not found: {trimmed}.")),
    };
    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let mut lines = std::io::BufReader::new(file).lines();
    let first = lines.next().and_then(|line| line.ok()).unwrap_or_default();
    let first = first.trim();
    let Some((hash, _)) = first.split_once(':') else {
        return ProbeVerdict::failed(
            "File does not appear to be a valid HIBP hash list (unexpected format).",
        );
    };
    if hash.len() != 40 || !hash.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return ProbeVerdict::failed(
            "File does not appear to be a valid HIBP hash list (expected 40-char SHA-1 hash).",
        );
    }
    ProbeVerdict::ok(format!("File looks valid. Size: {}.", format_bytes(size)))
}

/// Human byte size, v2's `_fmt_size` units.
fn format_bytes(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1024.0 {
            return format!("{size:.1} {unit}");
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

/// Neutral mount message when completed jobs exist but no sampled job
/// folder remains under the mount. A moved folder is not evidence of a
/// wrong mount, and any sampled folder that could be read settles it.
fn mount_message(
    name: &str,
    downloads_mount: &str,
    completed_downloads: usize,
    sampled_downloads: usize,
) -> Option<String> {
    if completed_downloads > 0 && sampled_downloads == 0 {
        Some(format!(
            "Could not verify the {name} downloads mount against {downloads_mount} - \
             the sampled job folders are no longer there or do not map under this \
             mount; they may have been moved after import."
        ))
    } else {
        None
    }
}

/// The verdict over a built Usenet queue: health, then the category
/// picker, the client-side completed dir and the mount diagnosis over
/// the submitted mount. Shared by SABnzbd and NZBGet.
async fn usenet_verdict(queue: UsenetQueue, downloads_mount: &str) -> UsenetClientVerdict {
    let name = match queue {
        UsenetQueue::Sabnzbd(_) => "SABnzbd",
        UsenetQueue::Nzbget(_) => "NZBGet",
    };
    let health = queue.health_check().await;
    if health.status != "ok" {
        return UsenetClientVerdict {
            valid: false,
            version: health.version,
            message: if health.message.is_empty() {
                format!("{name} unreachable.")
            } else {
                health.message
            },
            categories: Vec::new(),
            complete_dir: None,
            diagnosis: None,
        };
    }
    let categories = queue.get_categories().await.unwrap_or_default();
    let complete_dir = queue
        .get_complete_dir()
        .await
        .ok()
        .filter(|dir| !dir.is_empty());
    // The submitted mount is diagnosed, not the stored one, so an unsaved
    // correction already shows the fixed verdict.
    let raw = queue.diagnose_downloads_mount().await;
    let mount_message = mount_message(
        name,
        downloads_mount,
        raw.completed_downloads,
        raw.sampled_downloads,
    );
    let version = health.version.clone().unwrap_or_default();
    UsenetClientVerdict {
        valid: true,
        version: health.version,
        message: format!("{name} {version}").trim_end().to_owned(),
        categories,
        complete_dir,
        diagnosis: Some(UsenetMountDiagnosis {
            mount_has_files: raw.mount_has_files,
            resolvable_downloads: raw.resolvable_downloads as i64,
            sampled_downloads: raw.sampled_downloads as i64,
            mount_message,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::mount_message;

    #[test]
    fn no_sampled_folder_is_could_not_verify_not_wrong_mount() {
        let message = mount_message("SABnzbd", "/downloads", 3, 0)
            .expect("completed jobs with no sampled folder");
        assert!(
            message.contains("Could not verify"),
            "neutral wording: {message}"
        );
        assert!(
            message.contains("moved after import"),
            "names the move: {message}"
        );
        assert!(
            !message.contains("wrong folder"),
            "a moved folder is not a wrong mount: {message}"
        );
    }

    #[test]
    fn one_sampled_folder_settles_the_mount() {
        assert_eq!(mount_message("SABnzbd", "/downloads", 3, 1), None);
        assert_eq!(mount_message("NZBGet", "/downloads", 3, 2), None);
    }

    #[test]
    fn no_completed_jobs_has_no_message() {
        assert_eq!(mount_message("SABnzbd", "/downloads", 0, 0), None);
    }
}
