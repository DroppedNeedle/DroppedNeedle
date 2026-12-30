//! Third-party accounts and keys: YouTube, Spotify, the
//! events sources, Wrapped, OIDC, and the Last.fm app key pair.

use super::*;

// --- youtube_settings (mask gap closed) -------------------------------------

/// YouTube connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct YouTubeConnection {
    /// API key (encrypted at rest; v2 returned it plaintext on GET).
    #[schema(value_type = String)]
    pub api_key: Secret,
    /// Master switch.
    pub enabled: bool,
    /// API search switch.
    pub api_enabled: bool,
    /// Daily quota limit (1-10000).
    pub daily_quota_limit: i64,
}

impl Default for YouTubeConnection {
    fn default() -> Self {
        Self {
            api_key: Secret::default(),
            enabled: false,
            api_enabled: false,
            daily_quota_limit: 80,
        }
    }
}

impl Section for YouTubeConnection {
    const KEY: &'static str = "youtube_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        check_range(
            Self::KEY,
            "daily_quota_limit",
            self.daily_quota_limit,
            1,
            10000,
        )
    }
}

impl SecretSection for YouTubeConnection {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "api_key",
            value: &mut self.api_key,
            strip: true,
            binding: SecretBinding::FixedHost,
        }]
    }
}

// --- spotify_settings -------------------------------------------------------

/// Spotify settings (OAuth client + import).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SpotifySettings {
    /// OAuth client id.
    pub client_id: String,
    /// OAuth client secret (encrypted at rest).
    pub client_secret: Secret,
    /// Master switch.
    pub enabled: bool,
    /// Redirect origin for OAuth.
    pub spotify_redirect_origin: String,
}

/// Whether the redirect origin is a bare http(s) origin: absolute URL
/// with a host and no path, query, or fragment (v2 GH-298: anything else
/// silently corrupts the value admins register in the Spotify dashboard).
/// Empty means the dynamic fallback and is always accepted.
#[must_use]
pub fn is_valid_spotify_redirect_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Some(after_scheme) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    if after_scheme.is_empty() {
        return false;
    }
    let host_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    if host_end == 0 {
        return false;
    }
    let rest = &after_scheme[host_end..];
    rest.is_empty() || rest == "/"
}

impl Section for SpotifySettings {
    const KEY: &'static str = "spotify_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        if !is_valid_spotify_redirect_origin(&self.spotify_redirect_origin) {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "spotify_redirect_origin",
                reason: "Spotify redirect origin must be an absolute http(s) URL \
                     with no path, query, or fragment"
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.client_id = self.client_id.trim().to_owned();
        self.spotify_redirect_origin = self.spotify_redirect_origin.trim().to_owned();
        while self.spotify_redirect_origin.ends_with('/') && self.spotify_redirect_origin.len() > 1
        {
            self.spotify_redirect_origin.pop();
        }
    }
}

impl SecretSection for SpotifySettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "client_secret",
            value: &mut self.client_secret,
            strip: false,
            binding: SecretBinding::FixedHost,
        }]
    }
}

// --- events -----------------------------------------------------------------

/// Events sweep scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventsSweepScope {
    /// Followed artists only.
    #[default]
    Followed,
    /// Every artist in the library index.
    Library,
}

/// Where a live-event listing came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// JamBase, matched by MusicBrainz artist id.
    Jambase,
    /// Ticketmaster Discovery.
    Ticketmaster,
    /// Skiddle (UK and Ireland).
    Skiddle,
}

crate::spelled!(EventSource {
    Jambase => "jambase",
    Ticketmaster => "ticketmaster",
    Skiddle => "skiddle",
});

impl std::str::FromStr for EventSource {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or(())
    }
}

/// Upcoming-events sources. The sweep runs daily at `poll_time`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct EventsSettings {
    /// Master switch.
    pub enabled: bool,
    /// Ticketmaster switch.
    pub ticketmaster_enabled: bool,
    /// Ticketmaster key (encrypted at rest).
    #[schema(value_type = String)]
    pub ticketmaster_api_key: Secret,
    /// Skiddle switch.
    pub skiddle_enabled: bool,
    /// Skiddle key (encrypted at rest).
    #[schema(value_type = String)]
    pub skiddle_api_key: Secret,
    /// JamBase switch.
    pub jambase_enabled: bool,
    /// JamBase key (encrypted at rest).
    #[schema(value_type = String)]
    pub jambase_api_key: Secret,
    /// Daily sweep time, server-local `HH:MM`.
    pub poll_time: String,
    /// Sweep scope.
    pub sweep_scope: EventsSweepScope,
    /// Which source's listing wins when two sources list the same gig
    /// with equally strong artist matches, first wins. Always holds every
    /// source once.
    pub source_order: Vec<EventSource>,
}

impl Default for EventsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            ticketmaster_enabled: false,
            ticketmaster_api_key: Secret::default(),
            skiddle_enabled: false,
            skiddle_api_key: Secret::default(),
            jambase_enabled: false,
            jambase_api_key: Secret::default(),
            poll_time: "06:00".to_owned(),
            sweep_scope: EventsSweepScope::Followed,
            source_order: EventSource::ALL.to_vec(),
        }
    }
}

impl EventsSettings {
    /// Whether `source` is switched on, and its key.
    #[must_use]
    pub fn source(&self, source: EventSource) -> (bool, &Secret) {
        match source {
            EventSource::Jambase => (self.jambase_enabled, &self.jambase_api_key),
            EventSource::Ticketmaster => (self.ticketmaster_enabled, &self.ticketmaster_api_key),
            EventSource::Skiddle => (self.skiddle_enabled, &self.skiddle_api_key),
        }
    }
}

impl Section for EventsSettings {
    const KEY: &'static str = "events";
    const EFFECTS: &'static [Effect] = &[Effect::KickEventsSweep];

    fn validate(&self) -> Result<(), ConfigError> {
        if !is_valid_hhmm(&self.poll_time) {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "poll_time",
                reason: format!("must be HH:MM (00:00-23:59), got {:?}", self.poll_time),
            });
        }
        Ok(())
    }

    /// Drop repeated sources and append any missing one in the default
    /// order, so a source added in a later release joins at the end.
    fn normalize(&mut self) {
        let mut order = Vec::with_capacity(EventSource::ALL.len());
        for source in self.source_order.iter().chain(EventSource::ALL.iter()) {
            if !order.contains(source) {
                order.push(*source);
            }
        }
        self.source_order = order;
    }
}

impl SecretSection for EventsSettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![
            SecretField {
                field: "ticketmaster_api_key",
                value: &mut self.ticketmaster_api_key,
                strip: true,
                binding: SecretBinding::FixedHost,
            },
            SecretField {
                field: "skiddle_api_key",
                value: &mut self.skiddle_api_key,
                strip: true,
                binding: SecretBinding::FixedHost,
            },
            SecretField {
                field: "jambase_api_key",
                value: &mut self.jambase_api_key,
                strip: true,
                binding: SecretBinding::FixedHost,
            },
        ]
    }
}

// --- wrapped_settings -------------------------------------------------------

/// Shared secret for the wrapped endpoints (service-to-service).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(default)]
pub struct WrappedSettings {
    /// API key (encrypted at rest).
    #[schema(value_type = String)]
    pub api_key: Secret,
}

impl Section for WrappedSettings {
    const KEY: &'static str = "wrapped_settings";
}

impl SecretSection for WrappedSettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "api_key",
            value: &mut self.api_key,
            strip: true,
            binding: SecretBinding::FixedHost,
        }]
    }
}

// --- oidc_settings ----------------------------------------------------------

/// Maximum character count for a custom SSO sign-in button label.
pub const MAX_LOGIN_BUTTON_LABEL_CHARS: usize = 60;
/// Maximum character count for a custom SSO sign-in intro line.
pub const MAX_LOGIN_DESCRIPTION_CHARS: usize = 200;
/// Maximum character count for an OIDC role claim path.
pub const MAX_OIDC_ROLE_CLAIM_CHARS: usize = 128;
/// Maximum dot-separated segments in a nested OIDC role claim path.
pub const MAX_OIDC_ROLE_CLAIM_SEGMENTS: usize = 8;
/// Maximum groups listed per OIDC role mapping tier.
pub const MAX_OIDC_ROLE_GROUPS: usize = 50;
/// Maximum character count for one OIDC group/role name.
pub const MAX_OIDC_ROLE_GROUP_CHARS: usize = 128;

/// Trim each group entry, drop blanks, and deduplicate preserving first-seen order.
pub fn clean_oidc_groups(groups: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::<&str>::new();
    let mut out = Vec::new();
    for group in groups {
        let trimmed = group.trim();
        if !trimmed.is_empty() && seen.insert(trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// True when `claim` is a valid non-empty OIDC role claim path.
pub fn is_valid_oidc_role_claim(claim: &str) -> bool {
    validate_oidc_role_claim(claim, true).is_ok()
}

fn validate_oidc_role_claim(claim: &str, require_valid: bool) -> Result<(), ConfigError> {
    if claim.chars().any(char::is_control) {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field: "role_claim",
            reason: "must not contain control characters".to_owned(),
        });
    }
    let trimmed = claim.trim();
    if trimmed.chars().count() > MAX_OIDC_ROLE_CLAIM_CHARS {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field: "role_claim",
            reason: format!("must be at most {MAX_OIDC_ROLE_CLAIM_CHARS} characters"),
        });
    }
    if !require_valid {
        return Ok(());
    }
    if trimmed.is_empty() {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field: "role_claim",
            reason: "is required while role mapping is enabled".to_owned(),
        });
    }
    if trimmed.split('.').any(str::is_empty) {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field: "role_claim",
            reason: "must not contain empty dot-separated segments".to_owned(),
        });
    }
    if trimmed.split('.').count() > MAX_OIDC_ROLE_CLAIM_SEGMENTS {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field: "role_claim",
            reason: format!("must have at most {MAX_OIDC_ROLE_CLAIM_SEGMENTS} segments"),
        });
    }
    Ok(())
}

fn validate_oidc_groups(field: &'static str, groups: &[String]) -> Result<(), ConfigError> {
    if groups.len() > MAX_OIDC_ROLE_GROUPS {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field,
            reason: format!("must list at most {MAX_OIDC_ROLE_GROUPS} groups"),
        });
    }
    for group in groups {
        if group.chars().any(char::is_control) {
            return Err(ConfigError::Validation {
                section: OidcConnection::KEY,
                field,
                reason: "must not contain control characters".to_owned(),
            });
        }
        if group.trim().chars().count() > MAX_OIDC_ROLE_GROUP_CHARS {
            return Err(ConfigError::Validation {
                section: OidcConnection::KEY,
                field,
                reason: format!(
                    "each group must be at most {MAX_OIDC_ROLE_GROUP_CHARS} characters"
                ),
            });
        }
    }
    Ok(())
}

fn validate_oidc_copy(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ConfigError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field,
            reason: "must not contain control characters".to_owned(),
        });
    }
    if trimmed.chars().count() > max_chars {
        return Err(ConfigError::Validation {
            section: OidcConnection::KEY,
            field,
            reason: format!("must be at most {max_chars} characters"),
        });
    }
    Ok(())
}

fn sanitize_oidc_copy(value: &mut String, max_chars: usize) {
    let cleaned: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    *value = cleaned.trim().to_owned();
}

/// OIDC connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct OidcConnection {
    /// Master switch.
    pub enabled: bool,
    /// Issuer URL.
    pub issuer: String,
    /// Client id.
    pub client_id: String,
    /// Client secret (encrypted at rest).
    #[schema(value_type = String)]
    pub client_secret: Secret,
    /// Scopes.
    pub scopes: String,
    /// Redirect URI.
    pub redirect_uri: String,
    /// The login page starts single sign-on at once instead of showing its
    /// sign-in methods; `/login?local` still shows them. Only while single
    /// sign-on is on and set up.
    pub auto_redirect: bool,
    /// Optional custom label for the SSO sign-in button (blank keeps the
    /// default `"Continue with SSO"`).
    #[serde(default)]
    pub login_button_label: String,
    /// Optional custom intro line shown above the SSO sign-in button (blank
    /// keeps the default text).
    #[serde(default)]
    pub login_description: String,
    /// Map OIDC claims/groups to DroppedNeedle roles (`trusted` / `admin`).
    pub role_mapping_enabled: bool,
    /// Claim name or dot-separated path holding group/role names (default `"groups"`).
    pub role_claim: String,
    /// Exact group/role names mapped to DroppedNeedle's `trusted` role.
    pub trusted_groups: Vec<String>,
    /// Exact group/role names mapped to DroppedNeedle's `admin` role (takes precedence over trusted).
    pub admin_groups: Vec<String>,
    /// Re-sync roles from OIDC claims on every sign-in for existing bindings (off = first sign-in only).
    pub role_sync_on_login: bool,
}

impl Default for OidcConnection {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer: String::new(),
            client_id: String::new(),
            client_secret: Secret::default(),
            scopes: "openid email profile".to_owned(),
            redirect_uri: String::new(),
            auto_redirect: false,
            login_button_label: String::new(),
            login_description: String::new(),
            role_mapping_enabled: false,
            role_claim: "groups".to_owned(),
            trusted_groups: Vec::new(),
            admin_groups: Vec::new(),
            role_sync_on_login: false,
        }
    }
}

impl Section for OidcConnection {
    const KEY: &'static str = "oidc_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        validate_oidc_copy(
            "login_button_label",
            &self.login_button_label,
            MAX_LOGIN_BUTTON_LABEL_CHARS,
        )?;
        validate_oidc_copy(
            "login_description",
            &self.login_description,
            MAX_LOGIN_DESCRIPTION_CHARS,
        )?;
        let require_mapping = self.enabled && self.role_mapping_enabled;
        validate_oidc_role_claim(&self.role_claim, require_mapping)?;
        validate_oidc_groups("trusted_groups", &self.trusted_groups)?;
        validate_oidc_groups("admin_groups", &self.admin_groups)?;
        if require_mapping
            && clean_oidc_groups(&self.trusted_groups).is_empty()
            && clean_oidc_groups(&self.admin_groups).is_empty()
        {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "trusted_groups",
                reason: "add at least one trusted or admin group".to_owned(),
            });
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.issuer = self.issuer.trim().to_owned();
        sanitize_oidc_copy(&mut self.login_button_label, MAX_LOGIN_BUTTON_LABEL_CHARS);
        sanitize_oidc_copy(&mut self.login_description, MAX_LOGIN_DESCRIPTION_CHARS);
        self.role_claim = self.role_claim.trim().to_owned();
        self.trusted_groups = clean_oidc_groups(&self.trusted_groups);
        self.admin_groups = clean_oidc_groups(&self.admin_groups);
    }
}

impl SecretSection for OidcConnection {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "client_secret",
            value: &mut self.client_secret,
            strip: false,
            binding: SecretBinding::Origin {
                url: &self.issuer,
                url_field: "issuer",
            },
        }]
    }
}

// --- lastfm_settings ----------------------------------------------------------

/// Last.fm: the master switch plus the instance's app key pair (v2
/// parity). Users link their own Last.fm account with this pair; a user
/// may store their own pair instead, which wins for that user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(default)]
pub struct LastFmSettings {
    /// Master switch for Last.fm linking and scrobbling.
    pub enabled: bool,
    /// The instance's Last.fm API key (encrypted at rest).
    #[schema(value_type = String)]
    pub api_key: Secret,
    /// The instance's Last.fm shared secret (encrypted at rest).
    #[schema(value_type = String)]
    pub shared_secret: Secret,
}

impl Section for LastFmSettings {
    const KEY: &'static str = "lastfm_settings";
}

impl SecretSection for LastFmSettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![
            SecretField {
                field: "api_key",
                value: &mut self.api_key,
                strip: true,
                binding: SecretBinding::FixedHost,
            },
            SecretField {
                field: "shared_secret",
                value: &mut self.shared_secret,
                strip: true,
                binding: SecretBinding::FixedHost,
            },
        ]
    }
}

// --- sonos_settings ---------------------------------------------------------

/// Maximum number of manual Sonos LAN seed speaker IPs.
pub const MAX_SONOS_SEED_IPS: usize = 16;

/// Sonos speaker playback settings: local LAN UPnP and optional Sonos Cloud.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(default)]
pub struct SonosSettings {
    /// Play to Sonos S1/S2 speakers on the local network via UPnP (:1400).
    pub local_enabled: bool,
    /// When true, only admins and curators may control local LAN Sonos rooms.
    /// Defaults to false so any signed-in user may play their permitted tracks.
    pub local_admin_only: bool,
    /// Optional literal private LAN IPs used to seed ZoneGroupTopology when
    /// SSDP multicast is blocked (e.g. Docker bridge mode).
    pub local_seed_ips: Vec<String>,
    /// Optional speaker-reachable base URL (e.g. `http://192.168.1.10:8688`)
    /// when speakers cannot reach DroppedNeedle at the browser's host address.
    pub local_server_url: String,
    /// Optional Sonos Cloud Control mode (for remote servers).
    pub cloud_enabled: bool,
    /// Sonos Cloud OAuth client key.
    pub client_id: String,
    /// Sonos Cloud OAuth client secret (encrypted at rest).
    #[schema(value_type = String)]
    pub client_secret: Secret,
    /// Public HTTPS origin Sonos Cloud speakers fetch audio from.
    pub speaker_address: String,
}

impl SonosSettings {
    /// Whether local LAN Sonos playback is switched on.
    #[must_use]
    pub fn local_ready(&self) -> bool {
        self.local_enabled
    }

    /// Whether Sonos Cloud Control is configured and switched on.
    #[must_use]
    pub fn cloud_ready(&self) -> bool {
        self.cloud_enabled
            && !self.client_id.trim().is_empty()
            && !self.client_secret.expose().trim().is_empty()
            && !self.speaker_address.trim().is_empty()
    }

    /// Whether at least one Sonos transport is ready.
    #[must_use]
    pub fn any_ready(&self) -> bool {
        self.local_ready() || self.cloud_ready()
    }
}

fn clean_sonos_seed_ips(ips: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::<String>::new();
    let mut out = Vec::new();
    for raw in ips {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canonical = trimmed
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.to_canonical().to_string())
            .unwrap_or_else(|_| trimmed.to_owned());
        if seen.insert(canonical.clone()) {
            out.push(canonical);
        }
    }
    out
}

fn validate_sonos_seed_ips(ips: &[String]) -> Result<(), ConfigError> {
    if ips.len() > MAX_SONOS_SEED_IPS {
        return Err(ConfigError::Validation {
            section: SonosSettings::KEY,
            field: "local_seed_ips",
            reason: format!("at most {MAX_SONOS_SEED_IPS} speaker IP addresses are allowed"),
        });
    }
    for raw in ips {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ip) = trimmed.parse::<std::net::IpAddr>() else {
            return Err(ConfigError::Validation {
                section: SonosSettings::KEY,
                field: "local_seed_ips",
                reason: "each entry must be a literal private IP address (no hostnames or ports)"
                    .to_owned(),
            });
        };
        if !crate::http_client::is_private_lan_ip(ip) {
            return Err(ConfigError::Validation {
                section: SonosSettings::KEY,
                field: "local_seed_ips",
                reason: "speaker IP addresses must be private LAN addresses (RFC 1918 or IPv6 ULA)"
                    .to_owned(),
            });
        }
    }
    Ok(())
}

fn validate_local_server_url(raw: &str) -> Result<(), ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return Err(ConfigError::Validation {
            section: SonosSettings::KEY,
            field: "local_server_url",
            reason: "must be a valid http(s) URL (for example http://192.168.1.10:8688)".to_owned(),
        });
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || crate::http_client::url_is_always_blocked_literal(&url)
    {
        return Err(ConfigError::Validation {
            section: SonosSettings::KEY,
            field: "local_server_url",
            reason: "must be an http(s) URL with a reachable host and no credentials, query, or fragment"
                .to_owned(),
        });
    }
    Ok(())
}

fn validate_cloud_speaker_address(raw: &str) -> Result<(), ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return Err(ConfigError::Validation {
            section: SonosSettings::KEY,
            field: "speaker_address",
            reason: "must be an absolute https:// origin with no path, query, or fragment"
                .to_owned(),
        });
    };
    let is_local_domain = match url.host() {
        Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_)) => false,
        Some(url::Host::Domain(domain)) => {
            let host_lower = domain.trim_end_matches('.').to_ascii_lowercase();
            host_lower.is_empty()
                || !host_lower.contains('.')
                || host_lower.ends_with(".local")
                || host_lower.ends_with(".lan")
                || host_lower.ends_with(".home.arpa")
        }
        None => true,
    };
    if url.scheme() != "https"
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.path() != "" && url.path() != "/")
        || crate::http_client::url_is_non_public_literal(&url)
        || is_local_domain
    {
        return Err(ConfigError::Validation {
            section: SonosSettings::KEY,
            field: "speaker_address",
            reason:
                "must be a public https:// origin with no path, credentials, query, or fragment"
                    .to_owned(),
        });
    }
    Ok(())
}

impl Section for SonosSettings {
    const KEY: &'static str = "sonos_settings";
    const EFFECTS: &'static [Effect] = &[Effect::SonosSettingsChanged];

    fn validate(&self) -> Result<(), ConfigError> {
        validate_sonos_seed_ips(&self.local_seed_ips)?;
        validate_local_server_url(&self.local_server_url)?;
        validate_cloud_speaker_address(&self.speaker_address)?;
        Ok(())
    }

    fn normalize(&mut self) {
        self.local_seed_ips = clean_sonos_seed_ips(&self.local_seed_ips);
        self.local_server_url = self
            .local_server_url
            .trim()
            .trim_end_matches('/')
            .to_owned();
        self.client_id = self.client_id.trim().to_owned();
        self.speaker_address = self.speaker_address.trim().trim_end_matches('/').to_owned();
    }
}

impl SecretSection for SonosSettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "client_secret",
            value: &mut self.client_secret,
            strip: true,
            binding: SecretBinding::FixedHost,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::validate_cloud_speaker_address;

    #[test]
    fn accounts_sonos_cloud_speaker_address_accepts_public_ipv6_and_rejects_local() {
        for ok in [
            "https://[2606:4700::1]",
            "https://[2606:4700:4700::1111]:8443",
            "https://speakers.example.com",
        ] {
            assert!(
                validate_cloud_speaker_address(ok).is_ok(),
                "expected public origin {ok} to pass"
            );
        }
        for bad in [
            "https://[fc00::1]",
            "https://[::1]",
            "https://localhost",
            "https://sonos",
            "https://speaker.local",
            "https://speaker.lan",
            "https://speaker.home.arpa",
            "http://[2606:4700::1]",
            "https://[2606:4700::1]/path",
            "https://user@[2606:4700::1]",
        ] {
            assert!(
                validate_cloud_speaker_address(bad).is_err(),
                "expected origin {bad} to be rejected"
            );
        }
    }
}
