//! Live reads of the sign-in settings: which providers are on, the OIDC
//! connection, and the stable install ids sent to Plex and Jellyfin.
//!
//! Every read goes through a live handle, so an admin's change applies to
//! the next login without a restart.

use std::sync::Arc;

use reqwest::Url;

use super::oidc::OidcConfig;
use super::web_address;
use droppedneedle_kernel::db::DurableLane;
use droppedneedle_kernel::runtime_config::secret_sections::{
    JellyfinConnection, OidcConnection, PlexConnection, clean_oidc_groups,
};
use droppedneedle_kernel::runtime_config::sections::{
    DEFAULT_MIN_PASSWORD_LEN, InternalState, SecuritySettings,
};
use droppedneedle_kernel::runtime_config::{ConfigError, ConfigStore, Live, UpdateError};

/// Which sign-in methods the login page offers (v2 `AuthProvidersResponse`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnabledProviders {
    /// Username and password; off when `ALLOW_PASSWORD_LOGIN` is.
    pub local: bool,
    /// Plex PIN login.
    pub plex: bool,
    /// Jellyfin credential login.
    pub jellyfin: bool,
    /// OIDC single sign-on.
    pub oidc: bool,
    /// The login page starts OIDC sign-on at once; only with `oidc` on.
    pub oidc_auto_redirect: bool,
    /// Custom SSO sign-in button label; present only while `oidc` is true and non-blank.
    pub oidc_button_label: Option<String>,
    /// Custom intro line above the SSO button; present only while `oidc` is true and non-blank.
    pub oidc_login_description: Option<String>,
    /// Minimum length (in characters) for new or changed local passwords.
    pub min_password_length: u32,
}

struct OidcRead {
    config: OidcConfig,
    auto_redirect: bool,
    login_button_label: Option<String>,
    login_description: Option<String>,
}

/// The sign-in sections, read live: an admin's change applies to the next
/// login without a restart.
#[derive(Clone, Debug)]
pub struct SignInSettings {
    plex: Live<PlexConnection>,
    jellyfin: Live<JellyfinConnection>,
    oidc: Live<OidcConnection>,
    security: Live<SecuritySettings>,
    password_login: bool,
}

impl SignInSettings {
    /// Handles on the Plex, Jellyfin, OIDC and security sections, with
    /// password sign-in on.
    #[must_use]
    pub fn new(store: &ConfigStore) -> Self {
        Self {
            plex: store.live(),
            jellyfin: store.live(),
            oidc: store.live(),
            security: store.live(),
            password_login: true,
        }
    }

    /// The same, with password sign-in on or off (`ALLOW_PASSWORD_LOGIN`).
    #[must_use]
    pub fn with_password_login(store: &ConfigStore, password_login: bool) -> Self {
        Self {
            password_login,
            ..Self::new(store)
        }
    }

    /// Read the sign-in switches. An unreadable section reads as off.
    #[must_use]
    pub fn enabled_providers(&self) -> EnabledProviders {
        let oidc_read = self.oidc_settings();
        let oidc = oidc_read.config.is_usable();
        let min_password_length = self
            .security
            .read()
            .map(|section| section.effective_min_password_length() as u32)
            .unwrap_or(DEFAULT_MIN_PASSWORD_LEN);
        EnabledProviders {
            local: self.password_login,
            plex: self.plex_login_enabled(),
            jellyfin: self.jellyfin_login_server().is_some(),
            oidc,
            oidc_auto_redirect: oidc && oidc_read.auto_redirect,
            oidc_button_label: if oidc {
                oidc_read.login_button_label
            } else {
                None
            },
            oidc_login_description: if oidc {
                oidc_read.login_description
            } else {
                None
            },
            min_password_length,
        }
    }

    /// True when the admin turned Plex login on and saved a valid Plex server
    /// URL and non-blank token. Keeps `enabled` (media integration)
    /// independent so Plex login can run without enabling Plex media browsing.
    #[must_use]
    pub fn plex_login_enabled(&self) -> bool {
        match self.plex.get() {
            Ok(section) => section.login_ready(),
            Err(error) => {
                tracing::warn!(%error, "cannot read plex settings; plex login is off");
                false
            }
        }
    }

    /// True when stored settings have Plex login switched on without a valid
    /// Plex server URL and non-blank token (for example, from an older
    /// database). Plex sign-in stays off until both are set.
    #[must_use]
    pub fn plex_login_incomplete(&self) -> bool {
        matches!(
            self.plex.get(),
            Ok(section) if section.login_enabled && !section.login_ready()
        )
    }

    /// The Jellyfin server's address when Jellyfin login is on and the
    /// server is set up with a web address, else `None`. Like Plex login,
    /// it does not need the media integration: a server used only to sign
    /// in leaves Use Jellyfin off, so nothing reads music from it.
    #[must_use]
    pub fn jellyfin_login_server(&self) -> Option<Url> {
        match self.jellyfin.get() {
            Ok(section) if section.login_enabled => {
                if section.jellyfin_url.trim().is_empty() {
                    return None;
                }
                let url = web_address(&section.jellyfin_url);
                if url.is_none() {
                    tracing::warn!(
                        "the saved Jellyfin address is not a web address; jellyfin login is off"
                    );
                }
                url
            }
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(%error, "cannot read jellyfin settings; jellyfin login is off");
                None
            }
        }
    }

    /// The OIDC connection with the client secret decrypted. Never log it.
    /// An unreadable section reads as disabled.
    #[must_use]
    pub fn oidc_config(&self) -> OidcConfig {
        self.oidc_settings().config
    }

    /// The OIDC connection, auto-redirect switch, and optional login copy,
    /// from one read of the section. An unreadable section reads as disabled.
    fn oidc_settings(&self) -> OidcRead {
        let non_blank = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        match self.oidc.get() {
            Ok(connection) => {
                let secret = connection.client_secret.expose();
                let config = OidcConfig {
                    enabled: connection.enabled,
                    issuer: connection.issuer.clone(),
                    client_id: connection.client_id.clone(),
                    client_secret: (!secret.is_empty()).then(|| secret.to_owned()),
                    redirect_uri: connection.redirect_uri.clone(),
                    scopes: connection.scopes.clone(),
                    role_mapping_enabled: connection.role_mapping_enabled,
                    role_claim: connection.role_claim.trim().to_owned(),
                    trusted_groups: clean_oidc_groups(&connection.trusted_groups),
                    admin_groups: clean_oidc_groups(&connection.admin_groups),
                    role_sync_on_login: connection.role_sync_on_login,
                };
                OidcRead {
                    config,
                    auto_redirect: connection.auto_redirect,
                    login_button_label: non_blank(&connection.login_button_label),
                    login_description: non_blank(&connection.login_description),
                }
            }
            Err(error) => {
                tracing::warn!(%error, "cannot read oidc settings; oidc login is off");
                let config = OidcConfig {
                    enabled: false,
                    issuer: String::new(),
                    client_id: String::new(),
                    client_secret: None,
                    redirect_uri: String::new(),
                    scopes: String::new(),
                    role_mapping_enabled: false,
                    role_claim: String::new(),
                    trusted_groups: Vec::new(),
                    admin_groups: Vec::new(),
                    role_sync_on_login: false,
                };
                OidcRead {
                    config,
                    auto_redirect: false,
                    login_button_label: None,
                    login_description: None,
                }
            }
        }
    }
}

/// The stable ids this install presents to Plex and Jellyfin.
#[derive(Clone)]
pub struct InstallIds {
    store: Arc<ConfigStore>,
    /// Used only when no id could be stored: random per process, never a
    /// value shared with other installs.
    fallback: Arc<str>,
}

impl InstallIds {
    /// Read ids from the shared store.
    pub fn new(store: Arc<ConfigStore>) -> Self {
        Self {
            store,
            fallback: uuid::Uuid::new_v4().to_string().into(),
        }
    }

    fn stored_or_fallback(&self, pick: impl FnOnce(InternalState) -> Option<String>) -> String {
        match self.store.get::<InternalState>().ok().and_then(pick) {
            Some(id) => id,
            None => {
                tracing::warn!("no install id is stored; using a temporary one until restart");
                self.fallback.to_string()
            }
        }
    }

    /// Create any missing id, in one settings write that keeps ids already
    /// stored. Called once at boot so request paths only read (v2 created
    /// them lazily with `get_or_create_setting`).
    pub async fn ensure(&self) -> Result<(), ConfigError> {
        self.store
            .update::<InternalState, ConfigError, _>(DurableLane::Background, |mut internal| {
                internal
                    .plex_client_id
                    .get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
                internal
                    .droppedneedle_device_id
                    .get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
                Ok(internal)
            })
            .await
            .map(|_| ())
            .map_err(|error| match error {
                UpdateError::Rejected(error) | UpdateError::Config(error) => error,
            })
    }

    /// `X-Plex-Client-Identifier` for plex.tv calls.
    pub fn plex_client_id(&self) -> String {
        self.stored_or_fallback(|internal| internal.plex_client_id)
    }

    /// `DeviceId` for Jellyfin calls.
    pub fn jellyfin_device_id(&self) -> String {
        self.stored_or_fallback(|internal| internal.droppedneedle_device_id)
    }
}
