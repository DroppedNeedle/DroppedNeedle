//! Listening and discovery preferences: release-type filters, the
//! ListenBrainz reads switch and lyrics.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{Section, validation};
use crate::http_client::check_web_url;
use crate::runtime_config::Live;
use crate::runtime_config::error::ConfigError;

// --- user_preferences -----------------------------------------------------

/// Release-type filters for discovery and search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct UserPreferences {
    /// Primary release types (album, ep, single, ...).
    pub primary_types: Vec<String>,
    /// Secondary release types (studio, live, ...).
    pub secondary_types: Vec<String>,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            primary_types: ["album", "ep", "single"]
                .iter()
                .map(ToString::to_string)
                .collect(),
            secondary_types: ["studio"].iter().map(ToString::to_string).collect(),
        }
    }
}

impl Section for UserPreferences {
    const KEY: &'static str = "user_preferences";
}

// --- listening source -----------------------------------------------------

/// A listening-data service: the one the discover shelves, charts, radio and
/// enrichment answers name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ListenSource {
    /// ListenBrainz.
    #[default]
    Listenbrainz,
}

crate::spelled!(ListenSource {
    Listenbrainz => "listenbrainz",
});

// --- listenbrainz_settings ------------------------------------------------
// The switch for every ListenBrainz read the app makes (recommendations,
// popularity, search counts, genres, Discover, the Weekly Mix and Wrapped),
// on by default: a missing section or a stored `{}` reads on. v2 and earlier
// v3 builds stored `enabled`, `username` and `user_token` here for an
// instance account nothing used; those fields are ignored, so an old stored
// `"enabled": false` does not turn reads off. Each person's own scrobbling
// goes through their own link and is not affected.

/// ListenBrainz settings: the switch for the app's ListenBrainz reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ListenBrainzSettings {
    /// Read recommendations, popularity and genres from ListenBrainz.
    pub reads_enabled: bool,
}

impl Default for ListenBrainzSettings {
    fn default() -> Self {
        Self {
            reads_enabled: true,
        }
    }
}

impl Section for ListenBrainzSettings {
    const KEY: &'static str = "listenbrainz_settings";
}

/// Whether the app may read ListenBrainz now. A section that does not read
/// is off, never its default: the reads wait until it is saved again.
pub fn listenbrainz_reads_on(settings: &Live<ListenBrainzSettings>) -> bool {
    settings
        .read()
        .is_some_and(|settings| settings.reads_enabled)
}

// --- lyrics_settings (read-path lyrics provider) ---------------------------
// The switch for the online LRCLIB lookup on the library read path, on by
// default: a missing section or a stored `{}` reads on, and a stored
// `"enabled": false` stays off. This is the read-path toggle, not the
// library-management write block (`LyricsManagementSettings`): with it off,
// lyrics reads stay on the empty memory port and the server makes no lyrics
// network calls.

/// Maximum length in bytes accepted for a custom LRCLIB server address.
pub const MAX_LRCLIB_BASE_BYTES: usize = 2_048;

/// Lyrics settings: the switch and optional server address for online LRCLIB
/// lookups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct LyricsSettings {
    /// Look up lyrics on LRCLIB when the server has none for a track.
    pub enabled: bool,
    /// Optional self-hosted LRCLIB server address; blank or absent uses
    /// `https://lrclib.net`. Also used by Library Management lyrics lookups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

impl Default for LyricsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            base_url: None,
        }
    }
}

/// Validate and normalize an optional custom LRCLIB server address.
///
/// Empty/whitespace returns `Ok(None)` (meaning the default `lrclib.net`).
/// Non-empty values must be http(s) with no credentials, query, fragment,
/// control characters, or always-blocked address (LAN and loopback stay
/// allowed for self-hosted deployments). Trailing slashes and accidental
/// `/api` or `/api/get` suffixes are stripped.
pub fn normalize_lrclib_base_url(raw: &str) -> Result<Option<String>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err("contains control characters");
    }
    if trimmed.len() > MAX_LRCLIB_BASE_BYTES {
        return Err("must be 2048 bytes or fewer");
    }
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|_| "must be a valid http:// or https:// address")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("must use http:// or https://");
    }
    let has_empty_userinfo = trimmed
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .is_some_and(|authority| authority.contains('@'));
    if !parsed.username().is_empty() || parsed.password().is_some() || has_empty_userinfo {
        return Err("cannot include a username or password");
    }
    if !parsed.host_str().is_some_and(|host| !host.is_empty()) {
        return Err("must include a host");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("cannot include a query or fragment");
    }
    let Some(mut url) = check_web_url(&parsed) else {
        return Err("targets a blocked address");
    };
    let segments: Vec<String> = url
        .path_segments()
        .map(|parts| {
            parts
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let pop = if segments.len() >= 2
        && segments[segments.len() - 2] == "api"
        && segments[segments.len() - 1] == "get"
    {
        2
    } else if segments.last().is_some_and(|last| last == "api") {
        1
    } else {
        0
    };
    let keep = segments.len() - pop;
    if let Ok(mut parts) = url.path_segments_mut() {
        parts.clear();
        if keep > 0 {
            parts.extend(&segments[..keep]);
        }
    }
    let normalized = url.as_str().trim_end_matches('/').to_owned();
    if normalized.len() > MAX_LRCLIB_BASE_BYTES {
        return Err("must be 2048 bytes or fewer");
    }
    Ok(Some(normalized))
}

/// Whether `url` points at the public `lrclib.net` service (or any subdomain
/// of it), so public pacing and app-lookup limits keep applying.
#[must_use]
pub fn is_public_lrclib_host(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "lrclib.net" || host.ends_with(".lrclib.net")
}

impl Section for LyricsSettings {
    const KEY: &'static str = "lyrics_settings";

    fn validate(&self) -> Result<(), ConfigError> {
        if let Some(raw) = self.base_url.as_deref() {
            normalize_lrclib_base_url(raw)
                .map_err(|reason| validation(Self::KEY, "base_url", reason.to_owned()))?;
        }
        Ok(())
    }

    fn normalize(&mut self) {
        if let Some(raw) = self.base_url.as_deref()
            && let Ok(normalized) = normalize_lrclib_base_url(raw)
        {
            self.base_url = normalized;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LyricsSettings, Section, is_public_lrclib_host, normalize_lrclib_base_url};

    #[test]
    fn lyrics_settings_validates_and_normalizes_base_url() {
        let legacy: LyricsSettings =
            serde_json::from_str(r#"{"enabled": true}"#).expect("legacy JSON decodes");
        assert!(legacy.enabled);
        assert_eq!(legacy.base_url, None);

        let empty: LyricsSettings = serde_json::from_str("{}").expect("empty JSON decodes");
        assert!(empty.enabled);
        assert_eq!(empty.base_url, None);

        for (raw, expected) in [
            ("", None),
            ("   ", None),
            ("http://lrclib:3300", Some("http://lrclib:3300")),
            ("http://lrclib:3300/", Some("http://lrclib:3300")),
            ("http://lrclib:3300/api", Some("http://lrclib:3300")),
            ("http://lrclib:3300/api/", Some("http://lrclib:3300")),
            ("http://lrclib:3300/api/get", Some("http://lrclib:3300")),
            ("http://lrclib:3300/api/get///", Some("http://lrclib:3300")),
            (
                "https://lrclib.example.com/music/api/get/",
                Some("https://lrclib.example.com/music"),
            ),
            ("http://127.0.0.1:3300/api", Some("http://127.0.0.1:3300")),
            ("http://192.168.1.5:3300", Some("http://192.168.1.5:3300")),
        ] {
            assert_eq!(
                normalize_lrclib_base_url(raw),
                Ok(expected.map(str::to_owned)),
                "{raw:?}"
            );
        }

        let too_long = format!("https://lrclib.example.com/{}", "a".repeat(2050));
        for bad in [
            "file:///etc/passwd",
            "ftp://lrclib.example.com",
            "http://user:pass@lrclib.example.com",
            "http://@lrclib.example.com",
            "http://lrclib.example.com?x=1",
            "http://lrclib.example.com#frag",
            "http://169.254.169.254",
            "http://0.0.0.0:3300",
            "http://100.100.100.200",
            "http://[fe80::1]",
            "http://lrclib:3300\nfoo",
            "http://",
            too_long.as_str(),
        ] {
            assert!(normalize_lrclib_base_url(bad).is_err(), "{bad:?}");
            let settings = LyricsSettings {
                enabled: true,
                base_url: Some(bad.to_owned()),
            };
            assert!(settings.validate().is_err(), "{bad:?}");
        }

        for (raw, public) in [
            ("https://lrclib.net", true),
            ("https://LRCLIB.NET.", true),
            ("https://api.lrclib.net", true),
            ("http://lrclib:3300", false),
            ("http://127.0.0.1:3300", false),
            ("https://my-lrclib.net", false),
            ("https://lrclib.net.evil.example", false),
        ] {
            let parsed = reqwest::Url::parse(raw).expect("url parses");
            assert_eq!(is_public_lrclib_host(&parsed), public, "{raw}");
        }

        let mut invalid_stored = LyricsSettings {
            enabled: true,
            base_url: Some("http://169.254.169.254".to_owned()),
        };
        invalid_stored.normalize();
        assert_eq!(
            invalid_stored.base_url.as_deref(),
            Some("http://169.254.169.254"),
            "invalid stored base_url must not silently heal to lrclib.net"
        );
    }
}
