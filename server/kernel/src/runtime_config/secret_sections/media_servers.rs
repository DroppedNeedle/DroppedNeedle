//! Media server connections: Jellyfin, Navidrome, and Plex.

use super::*;

// --- jellyfin_settings (the section owns the URL; mask gap closed) ---------

/// Jellyfin connection. The section URL is the single owner (the top-level
/// mirror and the in-memory `Settings` mutation are gone).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct JellyfinConnection {
    /// Jellyfin base URL.
    pub jellyfin_url: String,
    /// API key (encrypted at rest; v2 returned it plaintext on GET).
    #[schema(value_type = String)]
    pub api_key: Secret,
    /// Jellyfin user id.
    pub user_id: String,
    /// Master switch.
    pub enabled: bool,
    /// Jellyfin login switch.
    pub login_enabled: bool,
}

impl Default for JellyfinConnection {
    fn default() -> Self {
        Self {
            jellyfin_url: "http://jellyfin:8096".to_owned(),
            api_key: Secret::default(),
            user_id: String::new(),
            enabled: false,
            login_enabled: false,
        }
    }
}

impl Section for JellyfinConnection {
    const KEY: &'static str = "jellyfin_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        if !self.jellyfin_url.starts_with("http://") && !self.jellyfin_url.starts_with("https://") {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "jellyfin_url",
                reason: "must start with http:// or https://".to_owned(),
            });
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.jellyfin_url = self.jellyfin_url.trim().to_owned();
        while self.jellyfin_url.ends_with('/') && self.jellyfin_url.len() > 1 {
            self.jellyfin_url.pop();
        }
    }
}

impl SecretSection for JellyfinConnection {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "api_key",
            value: &mut self.api_key,
            strip: false,
            binding: SecretBinding::Origin {
                url: &self.jellyfin_url,
                url_field: "jellyfin_url",
            },
        }]
    }
}

// --- navidrome_settings -----------------------------------------------------

/// Navidrome connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NavidromeConnection {
    /// Navidrome base URL.
    pub navidrome_url: String,
    /// Username.
    pub username: String,
    /// Password (encrypted at rest).
    #[schema(value_type = String)]
    pub password: Secret,
    /// Master switch.
    pub enabled: bool,
    /// .m3u8 export switch (off by default).
    pub playlist_sync_enabled: bool,
    /// Export directory Navidrome scans.
    pub playlist_sync_path: String,
    /// Export scope (`public`, or opt-in `all`).
    pub playlist_sync_scope: String,
    /// Remove exports that stop qualifying.
    pub playlist_sync_remove_deleted: bool,
}

impl Default for NavidromeConnection {
    fn default() -> Self {
        Self {
            navidrome_url: String::new(),
            username: String::new(),
            password: Secret::default(),
            enabled: false,
            playlist_sync_enabled: false,
            playlist_sync_path: String::new(),
            playlist_sync_scope: "public".to_owned(),
            playlist_sync_remove_deleted: true,
        }
    }
}

impl Section for NavidromeConnection {
    const KEY: &'static str = "navidrome_settings";

    fn normalize(&mut self) {
        self.navidrome_url = self.navidrome_url.trim().to_owned();
        while self.navidrome_url.ends_with('/') && self.navidrome_url.len() > 1 {
            self.navidrome_url.pop();
        }
        self.playlist_sync_path = self.playlist_sync_path.trim().to_owned();
        if self.playlist_sync_scope != "all" {
            self.playlist_sync_scope = "public".to_owned();
        }
    }
}

impl SecretSection for NavidromeConnection {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "password",
            value: &mut self.password,
            strip: false,
            binding: SecretBinding::Origin {
                url: &self.navidrome_url,
                url_field: "navidrome_url",
            },
        }]
    }
}

// --- plex_settings ----------------------------------------------------------

/// Whether `raw` is a usable Plex server base URL: an `http://` or
/// `https://` address with a non-empty host and no credentials, query,
/// fragment, whitespace, or control characters.
#[must_use]
pub fn is_valid_plex_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains('@')
        || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
    {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Plex connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, ToSchema)]
#[serde(default)]
pub struct PlexConnection {
    /// Plex base URL.
    pub plex_url: String,
    /// Plex token (encrypted at rest).
    #[schema(value_type = String)]
    pub plex_token: Secret,
    /// Master switch.
    pub enabled: bool,
    /// Plex login switch.
    pub login_enabled: bool,
    /// Music library ids.
    pub music_library_ids: Vec<String>,
}

impl PlexConnection {
    /// Whether Plex sign-in can run: the switch is on and both a valid
    /// Plex server URL and a non-blank token are saved. Call on a decrypted
    /// (`Plain`) section.
    #[must_use]
    pub fn login_ready(&self) -> bool {
        self.login_enabled && is_valid_plex_url(&self.plex_url) && !self.plex_token.is_blank()
    }
}

impl Section for PlexConnection {
    const KEY: &'static str = "plex_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        let url = self.plex_url.trim();
        if url.is_empty() {
            if self.login_enabled {
                return Err(ConfigError::Validation {
                    section: Self::KEY,
                    field: "plex_url",
                    reason: "required while login with Plex is enabled".to_owned(),
                });
            }
            return Ok(());
        }
        if !is_valid_plex_url(url) {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "plex_url",
                reason: "must be an http:// or https:// address with no credentials".to_owned(),
            });
        }
        Ok(())
    }

    fn normalize(&mut self) {
        self.plex_url = self.plex_url.trim().to_owned();
        while self.plex_url.ends_with('/') && self.plex_url.len() > 1 {
            self.plex_url.pop();
        }
    }
}

impl SecretSection for PlexConnection {
    fn secret_fields(&mut self) -> Vec<SecretField<'_>> {
        vec![SecretField {
            field: "plex_token",
            value: &mut self.plex_token,
            strip: false,
            binding: SecretBinding::Origin {
                url: &self.plex_url,
                url_field: "plex_url",
            },
        }]
    }

    fn validate_resolved(&self) -> Result<(), ConfigError> {
        if self.login_enabled && self.plex_token.is_blank() {
            return Err(ConfigError::Validation {
                section: Self::KEY,
                field: "plex_token",
                reason: "required while login with Plex is enabled".to_owned(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plex_url_validation_accepts_plain_http_and_https_addresses() {
        for valid in [
            "http://plex:32400",
            "https://plex.example.com",
            "https://plex.example.com:32400/",
            "http://192.168.1.50:32400",
            "http://[::1]:32400",
            "  http://plex:32400  ",
            "https://plex.example.com/subpath",
        ] {
            assert!(is_valid_plex_url(valid), "expected valid: {valid:?}");
        }
        for invalid in [
            "",
            "   ",
            "plex:32400",
            "ftp://plex:32400",
            "HTTP://plex:32400",
            "HTTPS://plex:32400",
            "http://",
            "http://:32400",
            "http://@plex:32400",
            "http://user:pass@plex:32400",
            "http://plex:32400?x=1",
            "http://plex:32400?",
            "http://plex:32400#f",
            "http://plex:32400#",
            "http://plex :32400",
            "http://plex:32400\nfoo",
            "http://plex:32400\tfoo",
            "http://plex:32400\x00",
        ] {
            assert!(!is_valid_plex_url(invalid), "expected invalid: {invalid:?}");
        }
    }

    #[test]
    fn plex_login_ready_requires_switch_valid_url_and_non_blank_token() {
        let mut conn = PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new("live-token"),
            enabled: false,
            login_enabled: true,
            music_library_ids: Vec::new(),
        };
        assert!(conn.login_ready());

        conn.login_enabled = false;
        assert!(!conn.login_ready());

        conn.login_enabled = true;
        conn.plex_url = String::new();
        assert!(!conn.login_ready());

        conn.plex_url = "ftp://plex:32400".to_owned();
        assert!(!conn.login_ready());

        conn.plex_url = "http://plex:32400".to_owned();
        conn.plex_token = Secret::new("   ");
        assert!(!conn.login_ready());
    }
}
