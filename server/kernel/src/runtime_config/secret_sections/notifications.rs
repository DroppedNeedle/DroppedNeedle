//! Outbound notifications master switch and shared ntfy server settings.

use reqwest::Url;

use super::*;
use crate::http_client::{
    check_web_url, header_safe_token, is_metabrainz_host, url_is_non_public_literal,
};

/// Longest ntfy server address accepted, in bytes.
pub const MAX_NTFY_SERVER_BYTES: usize = 2_048;

/// Instance-wide outbound notification settings (`config_sections` key `"notifications"`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NotificationSettings {
    /// Master switch for automatic outbound notification delivery.
    pub enabled: bool,
    /// Shared ntfy server base URL (empty disables ntfy targets).
    pub ntfy_server: String,
    /// Explicit opt-in allowing a self-hosted ntfy server on a private/LAN/loopback address
    /// (and permitting plaintext `http://` on that LAN). Cloud metadata addresses stay blocked.
    pub ntfy_allow_lan: bool,
    /// Optional Bearer access token sent to `ntfy_server` (encrypted at rest).
    #[schema(value_type = String)]
    pub ntfy_token: Secret,
}

/// Validate and normalize an admin-entered `ntfy_server` base URL.
///
/// Empty returns `Ok("")`. Non-empty requires `https://` when `!allow_lan`
/// (`http://` is permitted only when `allow_lan == true`), rejects credentials,
/// queries, fragments, control characters, official MetaBrainz hosts, always-blocked
/// IP literals, and non-public IP literals when `!allow_lan`, and strips trailing
/// slashes.
pub fn normalize_ntfy_server(raw: &str, allow_lan: bool) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > MAX_NTFY_SERVER_BYTES {
        return Err("The ntfy server address is too long.");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("The ntfy server address contains control characters.");
    }
    let parsed = Url::parse(trimmed).map_err(|_| "The ntfy server must be a valid URL.")?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_lan => {}
        "http" => {
            return Err(
                "Public ntfy servers must use https://. Turn on local network addresses to use http:// on your LAN.",
            );
        }
        _ => {
            return Err(
                "The ntfy server must use https:// (or http:// when local network addresses are allowed).",
            );
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("The ntfy server address cannot include a username or password.");
    }
    if let Err(err) = crate::runtime_config::origin::TargetOrigin::parse(trimmed) {
        return Err(match err {
            crate::runtime_config::origin::TargetOriginError::UserinfoOrBackslash => {
                "The ntfy server address cannot include a username or password."
            }
            _ => "The ntfy server must be a valid URL.",
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("The ntfy server address cannot include a query or fragment.");
    }
    let Some(mut url) = check_web_url(&parsed) else {
        return Err("The ntfy server targets a blocked address.");
    };
    if !allow_lan && url_is_non_public_literal(&url) {
        return Err(
            "Private or loopback ntfy addresses require turning on local network addresses.",
        );
    }
    let Some(host) = url.host_str() else {
        return Err("The ntfy server must include a host.");
    };
    if is_metabrainz_host(host) {
        return Err("Official MusicBrainz and ListenBrainz hosts cannot be used.");
    }
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop_if_empty();
    }
    let normalized = url.as_str().trim_end_matches('/').to_owned();
    if normalized.len() > MAX_NTFY_SERVER_BYTES {
        return Err("The ntfy server address is too long.");
    }
    Ok(normalized)
}

impl Section for NotificationSettings {
    const KEY: &'static str = "notifications";

    fn validate(&self) -> Result<(), ConfigError> {
        normalize_ntfy_server(&self.ntfy_server, self.ntfy_allow_lan).map_err(|reason| {
            ConfigError::Validation {
                section: Self::KEY,
                field: "ntfy_server",
                reason: reason.to_owned(),
            }
        })?;
        Ok(())
    }

    fn normalize(&mut self) {
        if let Ok(normalized) = normalize_ntfy_server(&self.ntfy_server, self.ntfy_allow_lan) {
            self.ntfy_server = normalized;
        } else {
            self.ntfy_server = self.ntfy_server.trim().to_owned();
        }
    }
}

impl SecretSection for NotificationSettings {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "ntfy_token",
            value: &mut self.ntfy_token,
            strip: true,
            binding: SecretBinding::Origin {
                url: &self.ntfy_server,
                url_field: "ntfy_server",
            },
        }]
    }

    fn validate_resolved(&self) -> Result<(), ConfigError> {
        let token = self.ntfy_token.expose();
        if !token.is_empty() && !header_safe_token(token) {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "ntfy_token",
                reason: "The ntfy access token must contain only printable ASCII characters without spaces or line breaks.".to_owned(),
            });
        }
        Ok(())
    }
}
