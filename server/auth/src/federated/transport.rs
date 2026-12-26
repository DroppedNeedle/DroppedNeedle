//! Which OIDC provider URLs the server may talk to.
//!
//! The rule, stated once: every provider URL (the issuer and each endpoint
//! its discovery document names) must pass [`check_web_url`] (http or https,
//! no credentials, no always-blocked address such as cloud metadata,
//! link-local, or unspecified) and drop any fragment. Plain `http` is allowed
//! only when the host is this machine or a private network: loopback,
//! RFC 1918, carrier-grade NAT (Tailscale lives there, excluding cloud
//! metadata), and IPv6 unique-local (excluding AWS IPv6 IMDS). A host name
//! over `http` must resolve to such addresses only, and an `https` issuer's
//! discovery document may never downgrade any endpoint to plain `http`.

use std::net::IpAddr;
use std::time::Duration;

use droppedneedle_kernel::http_client::{
    check_web_url, keep_lan_address, literal_ip, url_is_always_blocked_literal,
};
use reqwest::Url;

/// Maximum time spent resolving an `http://` OIDC provider hostname.
const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

const PLAIN_HTTP_REFUSAL: &str = "OIDC provider URL uses plain http on a public address. Use \
     https, or keep the provider on this machine or your local network";

/// True for the addresses plain `http` is allowed on: delegates to the kernel
/// factory's single [`keep_lan_address`] rule (excludes link-local, IMDS,
/// unspecified, multicast, broadcast, and public addresses).
pub fn is_local_address(ip: IpAddr) -> bool {
    keep_lan_address(ip)
}

fn is_localhost_name(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".localhost")
}

/// Decide whether the server may call `raw`, returning the canonicalized,
/// fragment-stripped [`Url`]. Rejects control characters, credentials, and
/// always-blocked literal addresses on both `http://` and `https://`, and
/// resolves host names served over plain `http://` under a 5 s timeout.
pub async fn check_provider_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err("OIDC provider URL must not contain control characters".to_owned());
    }
    let parsed =
        Url::parse(trimmed).map_err(|_| "OIDC provider URL is not a valid URL".to_owned())?;
    let Some(checked) = check_web_url(&parsed) else {
        return Err(
            "OIDC provider URL must use https (or local http) with no credentials and no blocked address"
                .to_owned(),
        );
    };
    if checked.scheme() == "https" {
        return Ok(checked);
    }
    if let Some(ip) = literal_ip(&checked) {
        return if is_local_address(ip) {
            Ok(checked)
        } else {
            Err(PLAIN_HTTP_REFUSAL.to_owned())
        };
    }
    let Some(host) = checked.host_str() else {
        return Err(PLAIN_HTTP_REFUSAL.to_owned());
    };
    if is_localhost_name(host) {
        return Ok(checked);
    }
    let port = checked.port_or_known_default().unwrap_or(80);
    let addresses: Vec<_> =
        match tokio::time::timeout(DNS_LOOKUP_TIMEOUT, tokio::net::lookup_host((host, port))).await
        {
            Ok(Ok(addresses)) => addresses.collect(),
            Ok(Err(_)) | Err(_) => return Err("Cannot resolve the OIDC provider host".to_owned()),
        };
    if !addresses.is_empty()
        && addresses
            .iter()
            .all(|address| is_local_address(address.ip()))
    {
        Ok(checked)
    } else {
        Err(PLAIN_HTTP_REFUSAL.to_owned())
    }
}

/// Decide whether a discovery document endpoint may be used for `issuer`:
/// rejects any `https` -> `http` downgrade, then applies [`check_provider_url`]
/// and returns the canonicalized, fragment-stripped [`Url`].
pub async fn check_discovery_endpoint(issuer: &Url, raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err("OIDC discovery endpoint must not contain control characters".to_owned());
    }
    let parsed =
        Url::parse(trimmed).map_err(|_| "OIDC discovery endpoint is not a valid URL".to_owned())?;
    if issuer.scheme() == "https" && parsed.scheme() != "https" {
        return Err(
            "OIDC discovery endpoint cannot downgrade an https issuer to plain http".to_owned(),
        );
    }
    check_provider_url(trimmed).await
}

/// Validate every present, non-empty endpoint URL in a raw OIDC discovery JSON
/// document against `issuer` using [`check_discovery_endpoint`].
pub async fn check_discovery_json_endpoints(
    issuer: &Url,
    doc: &serde_json::Value,
) -> Result<(), String> {
    for field in [
        "authorization_endpoint",
        "token_endpoint",
        "jwks_uri",
        "userinfo_endpoint",
    ] {
        if let Some(raw) = doc
            .get(field)
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
        {
            check_discovery_endpoint(issuer, raw).await?;
        }
    }
    Ok(())
}

/// A quick check without DNS, for the boot-time warning: true when `url`
/// targets an always-blocked address or uses plain http on a host that is not
/// obviously local. Host names other than `localhost` count as not obviously
/// local; the login resolves them.
pub fn looks_public_http(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url.trim()) else {
        return false;
    };
    if url_is_always_blocked_literal(&parsed) {
        return true;
    }
    if parsed.scheme() != "http" {
        return false;
    }
    if let Some(ip) = literal_ip(&parsed) {
        return !is_local_address(ip);
    }
    match parsed.host_str() {
        Some(host) => !is_localhost_name(host),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn plain_http_is_allowed_only_on_local_addresses() {
        for url in [
            "https://idp.example.com",
            "https://8.8.8.8",
            "http://127.0.0.1:9000",
            "http://localhost:8080/realms/x",
            "http://localhost.:8080/realms/x",
            "http://192.168.1.20",
            "http://10.0.0.5",
            "http://100.64.0.1",
            "http://100.100.1.1",
            "http://[::1]:8080",
            "http://[fd12::1]",
        ] {
            assert!(check_provider_url(url).await.is_ok(), "{url}");
        }
        for url in [
            "http://8.8.8.8",
            "http://[2001:4860::8888]",
            "ftp://10.0.0.1",
            "https://idp.example.com/\x07bad",
        ] {
            assert!(check_provider_url(url).await.is_err(), "{url}");
        }
        assert!(looks_public_http("http://auth.example.com"));
        assert!(looks_public_http("http://169.254.169.254"));
        assert!(looks_public_http("https://169.254.169.254"));
        assert!(!looks_public_http("http://192.168.1.2"));
        assert!(!looks_public_http("http://localhost:8080"));
        assert!(!looks_public_http("http://localhost.:8080"));
        assert!(!looks_public_http("https://auth.example.com"));
    }

    #[tokio::test]
    async fn provider_url_blocks_imds_link_local_and_credentials_on_http_and_https() {
        for blocked in [
            "https://169.254.169.254/latest/meta-data",
            "https://[fd00:ec2::254]/latest",
            "https://100.100.100.200/latest",
            "https://[fe80::1]/oidc",
            "https://0.0.0.0/oidc",
            "https://u:p@idp.example/oidc",
            "http://169.254.169.254/latest/meta-data",
            "http://[fd00:ec2::254]/latest",
            "http://100.100.100.200/latest",
            "http://[fe80::1]/oidc",
            "http://0.0.0.0/oidc",
            "http://[::ffff:169.254.169.254]/oidc",
        ] {
            assert!(
                check_provider_url(blocked).await.is_err(),
                "{blocked} must be refused"
            );
        }
        for ip in [
            "169.254.169.254",
            "fe80::1",
            "100.100.100.200",
            "fd00:ec2::254",
        ] {
            assert!(
                !is_local_address(ip.parse().unwrap()),
                "{ip} must not be local"
            );
        }
    }

    #[tokio::test]
    async fn discovery_endpoint_blocks_downgrade_strips_fragment_and_allows_upgrade() {
        let https_issuer = check_provider_url(" HTTPS://IdP.Example/ ").await.unwrap();
        assert_eq!(https_issuer.scheme(), "https");

        for downgraded in [
            "http://127.0.0.1/token",
            "http://192.168.1.5/jwks",
            "http://localhost:8080/authorize",
            "http://idp.example/userinfo",
            "HTTP://127.0.0.1/token",
            "https://169.254.169.254/token",
            "https://[fd00:ec2::254]/jwks",
        ] {
            assert!(
                check_discovery_endpoint(&https_issuer, downgraded)
                    .await
                    .is_err(),
                "{downgraded} must be refused for an https issuer"
            );
        }

        let stripped = check_discovery_endpoint(&https_issuer, "https://idp.example/auth#smuggle")
            .await
            .unwrap();
        assert_eq!(stripped.as_str(), "https://idp.example/auth");

        let http_issuer = check_provider_url("http://127.0.0.1:9000").await.unwrap();
        let upgraded = check_discovery_endpoint(&http_issuer, "https://idp.example/token#frag")
            .await
            .unwrap();
        assert_eq!(upgraded.as_str(), "https://idp.example/token");
    }
}
