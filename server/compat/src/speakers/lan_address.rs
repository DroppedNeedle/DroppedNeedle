//! Speaker-reachable LAN base URL normalization and validation.

use droppedneedle_kernel::http_client::{is_private_lan_ip, literal_ip};

use crate::speakers::sonos_local::soap::TargetPolicy;
use crate::speakers::transport::SpeakerError;

/// Normalize an admin-configured `local_server_url`, rejecting credentials,
/// query strings, or fragments and appending `base_path` if absent.
pub(crate) fn normalize_local_server_url(
    raw: &str,
    base_path: &str,
) -> Result<String, SpeakerError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| SpeakerError::InvalidInput("invalid Local server address".to_owned()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(SpeakerError::InvalidInput(
            "Local server address must be an http(s) URL without credentials, query, or fragment"
                .to_owned(),
        ));
    }
    let clean_base = base_path.trim_end_matches('/');
    if !clean_base.is_empty() && !url.path().trim_end_matches('/').ends_with(clean_base) {
        Ok(format!("{trimmed}{clean_base}"))
    } else {
        Ok(trimmed.to_owned())
    }
}

/// Whether `raw` points at a LAN-reachable host a Sonos speaker can dial back.
/// Rejects `localhost`, loopback (except under test loopback policies), and
/// public internet hostnames/IPs.
pub(crate) fn is_speaker_reachable_lan_url(raw: &str, policy: &dyn TargetPolicy) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    if let Some(ip) = literal_ip(&url) {
        // In production LanOnlyPort1400, requires RFC 1918 / ULA (rejects loopback & public).
        // In test loopback mode, policy.allows_peer_ip(127.0.0.1) is true.
        return policy.allows_peer_ip(ip) || is_private_lan_ip(ip);
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return false;
    }
    // Admit `.local`, `.lan`, `.home.arpa`, or single-label internal LAN hostnames.
    lower.ends_with(".local")
        || lower.ends_with(".lan")
        || lower.ends_with(".home.arpa")
        || !lower.contains('.')
}
