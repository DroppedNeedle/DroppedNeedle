//! The caller's connection status and their own links: what Profile's
//! media-server rows read, and the sign-in and Disconnect behind them.
//!
//! The status keeps three facts apart: whether the admin set the server
//! up, whether the caller can browse it now (through their own link or the
//! shared account, as resolution picks), and the state of their own link.
//! A link is named even after the admin removes the server, so it can
//! still be removed. Only an asked-for check reads the server, and only
//! with the caller's own link: a refused shared account is the admin's to
//! fix and never reads as a reconnect. No link, no call.

use super::connections::{
    LinkSummary, Reads, ResolveError, ResolvedConnection, SaveError, UserLink, linked, shared,
};
use super::jellyfin::JellyfinAdapter;
use super::models::{ConnectionStatus, LinkState, SourceName};
use super::service::{
    PERSON_WAITING, RemotesFailure, RemotesResult, RemotesService, adapter_failure, resolve_failure,
};
use super::source::AdapterError;

/// What a user sends to link their own Navidrome or Jellyfin account.
#[derive(Clone)]
pub struct AccountLogin {
    /// Login name on the server.
    pub username: String,
    /// Password. Navidrome keeps it sealed; Jellyfin trades it for a token
    /// and drops it.
    pub password: String,
}

impl RemotesService {
    /// Connection status for one source. Never carries credential
    /// material. With `check`, the caller's own link is tried on the
    /// server: a refusal reads as `reconnect`, and a server that does not
    /// answer leaves it `linked`.
    pub async fn connection(
        &self,
        user_id: &str,
        source: SourceName,
        check: bool,
    ) -> RemotesResult<ConnectionStatus> {
        let server = self
            .resolver
            .server(source)
            .map_err(|error| resolve_failure(source, error))?;
        let Some(server) = server else {
            let link = match self.resolver.link(user_id, source).await {
                Ok(Some(_)) => LinkState::Linked,
                Ok(None) => LinkState::None,
                Err(ResolveError::Stale) => LinkState::Reconnect,
                Err(error) => return Err(resolve_failure(source, error)),
            };
            return Ok(ConnectionStatus {
                source,
                configured: false,
                connected: false,
                link,
                account_label: String::new(),
                server_url: None,
            });
        };
        let link = match self
            .resolver
            .usable_link(user_id, &server, source, PERSON_WAITING)
            .await
        {
            Ok(Some(link)) => {
                let own = linked(user_id, &server, link);
                let (server_url, account_label) = (own.base_url.clone(), own.account_label.clone());
                if check && self.refused(own).await {
                    // Browsing goes through the refused link, not the
                    // shared account, so nothing can be browsed until it
                    // is fixed.
                    return Ok(ConnectionStatus {
                        source,
                        configured: true,
                        connected: false,
                        link: LinkState::Reconnect,
                        account_label: String::new(),
                        server_url: None,
                    });
                }
                return Ok(ConnectionStatus {
                    source,
                    configured: true,
                    connected: true,
                    link: LinkState::Linked,
                    account_label,
                    server_url: Some(server_url),
                });
            }
            Ok(None) => LinkState::None,
            // A stored link that no longer opens: browsing falls back to
            // the shared account, when there is one.
            Err(ResolveError::Stale) => LinkState::Reconnect,
            Err(error) => return Err(resolve_failure(source, error)),
        };
        let shared = shared(user_id, source, &server).ok();
        Ok(ConnectionStatus {
            source,
            configured: true,
            connected: shared.is_some(),
            link,
            account_label: shared
                .map(|shared| shared.account_label)
                .unwrap_or_default(),
            server_url: None,
        })
    }

    /// Whether the server refuses the caller's own link, asked once with
    /// a read any of its users may make, held to the source's bound on
    /// reads people wait for. Only a refusal counts: an outage or an odd
    /// answer says nothing about the login.
    async fn refused(&self, own: ResolvedConnection) -> bool {
        let source = own.source;
        let handle = self.resolver.client(&self.http, own, Reads::User);
        match handle.check_account().await {
            Ok(()) => false,
            Err(AdapterError::Auth) => true,
            Err(error) => {
                tracing::debug!(
                    source = source.as_str(),
                    %error,
                    "the link check got no answer; the link stays"
                );
                false
            }
        }
    }

    /// Link the caller's own Navidrome or Jellyfin account on the admin's
    /// server, replacing any earlier link. The credentials are checked
    /// live first; Navidrome keeps the password sealed, Jellyfin trades it
    /// for a user token. Plex links through its sign-in flow instead.
    pub async fn connect(
        &self,
        user_id: &str,
        source: SourceName,
        login: AccountLogin,
    ) -> RemotesResult<ConnectionStatus> {
        let server = self
            .resolver
            .server(source)
            .map_err(|error| resolve_failure(source, error))?
            .ok_or_else(|| {
                RemotesFailure::InvalidInput(format!(
                    "{} is not configured by the administrator",
                    source.display()
                ))
            })?;
        if login.username.trim().is_empty() || login.password.is_empty() {
            return Err(RemotesFailure::InvalidInput(format!(
                "A {} username and password are required",
                source.display()
            )));
        }
        let link = match source {
            SourceName::Navidrome => {
                let handle = self.resolver.client(
                    &self.http,
                    ResolvedConnection {
                        username: login.username.clone(),
                        ..ResolvedConnection::unsaved(
                            SourceName::Navidrome,
                            server.base_url.clone(),
                            login.password.clone(),
                        )
                    },
                    Reads::User,
                );
                handle.validate_connection().await.map_err(|error| {
                    rejected_login(SourceName::Navidrome, error, "username or password")
                })?;
                UserLink::Navidrome {
                    username: login.username,
                    password: login.password,
                }
            }
            SourceName::Jellyfin => {
                let session = JellyfinAdapter::authenticate_by_name(
                    &self.http,
                    &server.base_url,
                    &server.client_id,
                    &login.username,
                    &login.password,
                )
                .await
                .map_err(|error| {
                    rejected_login(SourceName::Jellyfin, error, "username or password")
                })?;
                UserLink::Jellyfin {
                    access_token: session.access_token,
                    jellyfin_user_id: session.user_id,
                    username: session.user_name,
                }
            }
            SourceName::Plex => {
                return Err(RemotesFailure::Unsupported(
                    "Plex accounts link through the Plex sign-in flow".to_owned(),
                ));
            }
        };
        self.resolver
            .save_link(user_id, &link)
            .await
            .map_err(save_failure)?;
        self.connection(user_id, source, false).await
    }

    /// Remove the caller's own link, also when the server is no longer set
    /// up. The shared admin account, when there is one, keeps the server
    /// usable.
    pub async fn disconnect(
        &self,
        user_id: &str,
        source: SourceName,
    ) -> RemotesResult<ConnectionStatus> {
        self.resolver
            .delete_link(user_id, source.as_str())
            .await
            .map_err(save_failure)?;
        self.connection(user_id, source, false).await
    }

    /// Every account the caller linked, across services.
    pub async fn links(&self, user_id: &str) -> RemotesResult<Vec<LinkSummary>> {
        self.resolver
            .list_links(user_id)
            .await
            .map_err(|error| RemotesFailure::Internal(error.to_string()))
    }
}

fn save_failure(error: SaveError) -> RemotesFailure {
    RemotesFailure::Internal(error.to_string())
}

/// A live credential check that failed: a rejection is the user's input,
/// anything else is the server.
fn rejected_login(source: SourceName, error: AdapterError, what: &str) -> RemotesFailure {
    match error {
        AdapterError::Auth => {
            RemotesFailure::InvalidInput(format!("Invalid {} {what}", source.display()))
        }
        other => adapter_failure(source, other),
    }
}
