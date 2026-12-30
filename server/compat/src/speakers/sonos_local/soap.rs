//! Sonos UPnP SOAP 1.1 client with strict LAN `:1400` SSRF confinement.
//!
//! All outbound calls go through `HttpClientFactory::lan_no_redirect()` (no
//! proxy, no redirects, LAN-only DNS). Targets are validated by [`TargetPolicy`]:
//! production uses [`LanOnlyPort1400`], which admits parsed literal RFC 1918
//! IPv4 or IPv6 ULA addresses only (zero hostnames, zero DNS rebinding) and
//! builds URLs exclusively from the validated `IpAddr` + `:1400` + hardcoded
//! static [`SoapPath`] constants.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::http_client::{HttpClientFactory, is_private_lan_ip, read_capped};
use droppedneedle_kernel::jobs::CancellationToken;
use reqwest::Client;

use super::didl::{escape_xml, format_upnp_duration};
use crate::speakers::transport::SpeakerError;

/// Maximum SOAP/XML response body read from a Sonos speaker (512 KiB).
pub const MAX_SOAP_BODY_BYTES: usize = 512 * 1024;

/// Default SOAP control timeout.
const SOAP_TIMEOUT: Duration = Duration::from_secs(5);

/// Faster timeout for discovery probes.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);

/// Hardcoded UPnP paths on Sonos `:1400` (never taken from untrusted XML).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoapPath {
    /// `/ZoneGroupTopology/Control`
    ZoneGroupTopology,
    /// `/MediaRenderer/AVTransport/Control`
    AvTransport,
    /// `/MediaRenderer/GroupRenderingControl/Control`
    GroupRenderingControl,
    /// `/xml/device_description.xml`
    DeviceDescription,
}

impl SoapPath {
    const fn path_str(self) -> &'static str {
        match self {
            Self::ZoneGroupTopology => "/ZoneGroupTopology/Control",
            Self::AvTransport => "/MediaRenderer/AVTransport/Control",
            Self::GroupRenderingControl => "/MediaRenderer/GroupRenderingControl/Control",
            Self::DeviceDescription => "/xml/device_description.xml",
        }
    }

    const fn service_urn(self) -> &'static str {
        match self {
            Self::ZoneGroupTopology => "urn:schemas-upnp-org:service:ZoneGroupTopology:1",
            Self::AvTransport => "urn:schemas-upnp-org:service:AVTransport:1",
            Self::GroupRenderingControl => "urn:schemas-upnp-org:service:GroupRenderingControl:1",
            Self::DeviceDescription => "",
        }
    }
}

/// Target confinement policy for outbound Sonos LAN SOAP calls and inbound
/// `/sonos/s/*` LAN media peer checks.
pub trait TargetPolicy: Send + Sync {
    /// Validate a speaker IP and format an exact `http://<ip>:<port><path>` URL.
    fn build_url(&self, ip: IpAddr, path: SoapPath) -> Result<String, SpeakerError>;

    /// Whether an inbound client IP may access `/sonos/s/*` LAN media routes.
    fn allows_peer_ip(&self, ip: IpAddr) -> bool;
}

/// Production LAN policy: parsed literal RFC 1918 IPv4 or IPv6 ULA ONLY,
/// strictly `http://` on port `1400` with static SOAP paths.
#[derive(Debug, Default, Clone, Copy)]
pub struct LanOnlyPort1400;

impl TargetPolicy for LanOnlyPort1400 {
    fn build_url(&self, ip: IpAddr, path: SoapPath) -> Result<String, SpeakerError> {
        if !is_private_lan_ip(ip) {
            return Err(SpeakerError::InvalidInput(
                "speaker target must be a private LAN IP address".to_owned(),
            ));
        }
        let canonical = ip.to_canonical();
        let host = match canonical {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        Ok(format!("http://{host}:1400{}", path.path_str()))
    }

    fn allows_peer_ip(&self, ip: IpAddr) -> bool {
        is_private_lan_ip(ip)
    }
}

/// Transport state read from `GetTransportInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportInfo {
    /// `PLAYING`, `PAUSED_PLAYBACK`, `STOPPED`, `TRANSITIONING`, etc.
    pub state: String,
    /// `OK` or fault status.
    pub status: String,
}

/// Position and active track info read from `GetPositionInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionInfo {
    /// 1-based track index in the speaker queue (`0` when empty).
    pub track_nr: usize,
    /// Current track URI (`http://...` or `x-rincon-...`).
    pub track_uri: String,
    /// Elapsed position in milliseconds.
    pub rel_time_ms: u64,
    /// Track duration in milliseconds.
    pub track_duration_ms: u64,
}

/// Sonos UPnP SOAP client.
#[derive(Clone)]
pub struct SoapClient {
    http: Client,
    policy: Arc<dyn TargetPolicy>,
}

impl SoapClient {
    /// Build over `HttpClientFactory::lan_no_redirect()` and a target policy,
    /// guaranteeing no redirects and no system proxy for LAN speaker UPnP calls.
    #[must_use]
    pub fn from_factory(factory: &HttpClientFactory, policy: Arc<dyn TargetPolicy>) -> Self {
        Self {
            http: factory.lan_no_redirect().clone(),
            policy,
        }
    }

    /// Reuse this client's `lan_no_redirect()` HTTP pool under another policy.
    #[must_use]
    pub fn clone_for_policy(&self, policy: Arc<dyn TargetPolicy>) -> Self {
        Self {
            http: self.http.clone(),
            policy,
        }
    }

    /// The active target confinement policy.
    pub fn policy(&self) -> &Arc<dyn TargetPolicy> {
        &self.policy
    }

    /// Fetch `/xml/device_description.xml` for generation (`swGen`) fallback.
    pub async fn get_device_description(&self, ip: IpAddr) -> Result<String, SpeakerError> {
        let url = self.policy.build_url(ip, SoapPath::DeviceDescription)?;
        let resp = self
            .http
            .get(&url)
            .timeout(DISCOVERY_TIMEOUT)
            .send()
            .await
            .map_err(|_| SpeakerError::Unreachable("speaker did not answer".to_owned()))?;
        if !resp.status().is_success() {
            return Err(SpeakerError::Unreachable(format!(
                "speaker returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        let bytes = read_capped(resp, MAX_SOAP_BODY_BYTES)
            .await
            .map_err(|_| SpeakerError::Unreachable("speaker response unreadable".to_owned()))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Call `ZoneGroupTopology#GetZoneGroupState`, returning the raw SOAP XML.
    pub async fn get_zone_group_state(&self, ip: IpAddr) -> Result<String, SpeakerError> {
        self.soap_call(
            ip,
            SoapPath::ZoneGroupTopology,
            "GetZoneGroupState",
            "",
            DISCOVERY_TIMEOUT,
        )
        .await
    }

    /// Clear `Q:0` on a coordinator before loading a new DroppedNeedle queue.
    pub async fn remove_all_tracks_from_queue(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "RemoveAllTracksFromQueue",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Enqueue up to 16 tracks in one SOAP call (`AddMultipleURIsToQueue`).
    /// Falls back cleanly to sequential `AddURIToQueue` calls ONLY when the
    /// speaker returns a UPnP SOAP fault (HTTP 500, e.g. older S1 firmware
    /// lacking the batch action), failing fast on transport/timeout errors.
    /// Returns the actual number of URIs accepted by the speaker (including a
    /// partial fallback run stopped by cancellation). On error, carries the
    /// count accepted before the failure alongside the error.
    pub async fn add_multiple_uris_to_queue(
        &self,
        ip: IpAddr,
        items: &[(String, String)],
        insert_at_1_based: usize,
        cancel: Option<&CancellationToken>,
    ) -> Result<usize, (usize, SpeakerError)> {
        if items.is_empty() {
            return Ok(0);
        }
        let uris: String = items
            .iter()
            .map(|(u, _)| escape_xml(u))
            .collect::<Vec<_>>()
            .join(" ");
        let metas: String = items
            .iter()
            .map(|(_, didl)| escape_xml(didl))
            .collect::<Vec<_>>()
            .join(" ");
        let body = format!(
            "<InstanceID>0</InstanceID>\
             <UpdateID>0</UpdateID>\
             <NumberOfURIs>{}</NumberOfURIs>\
             <EnqueuedURIs>{uris}</EnqueuedURIs>\
             <EnqueuedURIsMetaData>{metas}</EnqueuedURIsMetaData>\
             <ContainerURI></ContainerURI>\
             <ContainerMetaData></ContainerMetaData>\
             <DesiredFirstTrackNumberEnqueued>{insert_at_1_based}</DesiredFirstTrackNumberEnqueued>\
             <EnqueueAsNext>0</EnqueueAsNext>",
            items.len()
        );
        match self
            .soap_call_raw(
                ip,
                SoapPath::AvTransport,
                "AddMultipleURIsToQueue",
                &body,
                SOAP_TIMEOUT,
            )
            .await
        {
            Ok(_) => Ok(items.len()),
            Err(SoapFailure::Fault {
                http_status: 500, ..
            }) => {
                let mut accepted = 0usize;
                for (offset, (uri, didl)) in items.iter().enumerate() {
                    if cancel.is_some_and(CancellationToken::is_cancelled) {
                        return Ok(accepted);
                    }
                    let pos = if insert_at_1_based == 0 {
                        0
                    } else {
                        insert_at_1_based + offset
                    };
                    if let Err(err) = self.add_uri_to_queue(ip, uri, didl, pos).await {
                        return Err((accepted, err));
                    }
                    accepted += 1;
                }
                Ok(accepted)
            }
            Err(err) => Err((0, err.into_speaker_error())),
        }
    }

    /// Enqueue a single track (`AddURIToQueue`) with double-escaped DIDL-Lite.
    pub async fn add_uri_to_queue(
        &self,
        ip: IpAddr,
        uri: &str,
        didl: &str,
        insert_at_1_based: usize,
    ) -> Result<(), SpeakerError> {
        let body = format!(
            "<InstanceID>0</InstanceID>\
             <EnqueuedURI>{}</EnqueuedURI>\
             <EnqueuedURIMetaData>{}</EnqueuedURIMetaData>\
             <DesiredFirstTrackNumberEnqueued>{insert_at_1_based}</DesiredFirstTrackNumberEnqueued>\
             <EnqueueAsNext>0</EnqueueAsNext>",
            escape_xml(uri),
            escape_xml(didl),
        );
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "AddURIToQueue",
                &body,
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Remove a 1-based range of tracks from `Q:0` (`RemoveTrackRangeFromQueue`).
    pub async fn remove_track_range_from_queue(
        &self,
        ip: IpAddr,
        starting_index_1_based: usize,
        number_of_tracks: usize,
    ) -> Result<(), SpeakerError> {
        if number_of_tracks == 0 {
            return Ok(());
        }
        let body = format!(
            "<InstanceID>0</InstanceID>\
             <UpdateID>0</UpdateID>\
             <StartingIndex>{starting_index_1_based}</StartingIndex>\
             <NumberOfTracks>{number_of_tracks}</NumberOfTracks>"
        );
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "RemoveTrackRangeFromQueue",
                &body,
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Point a speaker at a queue (`x-rincon-queue:<RINCON>#0`) or coordinator
    /// (`x-rincon:<RINCON>`).
    pub async fn set_av_transport_uri(
        &self,
        ip: IpAddr,
        uri: &str,
        metadata: &str,
    ) -> Result<(), SpeakerError> {
        let body = format!(
            "<InstanceID>0</InstanceID>\
             <CurrentURI>{}</CurrentURI>\
             <CurrentURIMetaData>{}</CurrentURIMetaData>",
            escape_xml(uri),
            escape_xml(metadata),
        );
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "SetAVTransportURI",
                &body,
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Start or resume playback.
    pub async fn play(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "Play",
                "<InstanceID>0</InstanceID><Speed>1</Speed>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Pause playback.
    pub async fn pause(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "Pause",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Stop playback.
    pub async fn stop(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "Stop",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Skip to next track.
    pub async fn next(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "Next",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Skip to previous track.
    pub async fn previous(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "Previous",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Seek to a 1-based queue track number (`TRACK_NR`).
    pub async fn seek_track(&self, ip: IpAddr, track_1_based: usize) -> Result<(), SpeakerError> {
        let body = format!(
            "<InstanceID>0</InstanceID><Unit>TRACK_NR</Unit><Target>{track_1_based}</Target>"
        );
        let _ = self
            .soap_call(ip, SoapPath::AvTransport, "Seek", &body, SOAP_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Seek to a relative time offset within the current track (`REL_TIME`).
    pub async fn seek_rel_time(&self, ip: IpAddr, position_ms: u64) -> Result<(), SpeakerError> {
        let target = format_upnp_duration(position_ms);
        let body =
            format!("<InstanceID>0</InstanceID><Unit>REL_TIME</Unit><Target>{target}</Target>");
        let _ = self
            .soap_call(ip, SoapPath::AvTransport, "Seek", &body, SOAP_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Snapshot group member ratios before setting group volume (Sonos UPnP requirement).
    pub async fn snapshot_group_volume(&self, ip: IpAddr) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::GroupRenderingControl,
                "SnapshotGroupVolume",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Set group volume (0..=100), snapshotting ratios first.
    pub async fn set_group_volume(&self, ip: IpAddr, volume: u8) -> Result<(), SpeakerError> {
        let clamped = volume.min(100);
        // Best-effort snapshot before group volume scaling.
        let _ = self.snapshot_group_volume(ip).await;
        let body = format!("<InstanceID>0</InstanceID><DesiredVolume>{clamped}</DesiredVolume>");
        let _ = self
            .soap_call(
                ip,
                SoapPath::GroupRenderingControl,
                "SetGroupVolume",
                &body,
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Read current group volume (0..=100).
    pub async fn get_group_volume(&self, ip: IpAddr) -> Result<u8, SpeakerError> {
        let xml = self
            .soap_call(
                ip,
                SoapPath::GroupRenderingControl,
                "GetGroupVolume",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        let text = extract_xml_element_text(&xml, "CurrentVolume").unwrap_or_default();
        Ok(text.trim().parse::<u8>().unwrap_or(0).min(100))
    }

    /// Set group mute state.
    pub async fn set_group_mute(&self, ip: IpAddr, muted: bool) -> Result<(), SpeakerError> {
        let val = if muted { 1 } else { 0 };
        let body = format!("<InstanceID>0</InstanceID><DesiredMute>{val}</DesiredMute>");
        let _ = self
            .soap_call(
                ip,
                SoapPath::GroupRenderingControl,
                "SetGroupMute",
                &body,
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Read current group mute state.
    pub async fn get_group_mute(&self, ip: IpAddr) -> Result<bool, SpeakerError> {
        let xml = self
            .soap_call(
                ip,
                SoapPath::GroupRenderingControl,
                "GetGroupMute",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        let text = extract_xml_element_text(&xml, "CurrentMute").unwrap_or_default();
        Ok(matches!(text.trim(), "1" | "true" | "TRUE"))
    }

    /// Remove a member speaker from its current group.
    pub async fn become_coordinator_of_standalone_group(
        &self,
        ip: IpAddr,
    ) -> Result<(), SpeakerError> {
        let _ = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "BecomeCoordinatorOfStandaloneGroup",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Poll transport playback state (`GetTransportInfo`).
    pub async fn get_transport_info(&self, ip: IpAddr) -> Result<TransportInfo, SpeakerError> {
        let xml = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "GetTransportInfo",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        Ok(TransportInfo {
            state: extract_xml_element_text(&xml, "CurrentTransportState")
                .unwrap_or_else(|| "STOPPED".to_owned()),
            status: extract_xml_element_text(&xml, "CurrentTransportStatus")
                .unwrap_or_else(|| "OK".to_owned()),
        })
    }

    /// Poll current queue position and track URI (`GetPositionInfo`).
    pub async fn get_position_info(&self, ip: IpAddr) -> Result<PositionInfo, SpeakerError> {
        let xml = self
            .soap_call(
                ip,
                SoapPath::AvTransport,
                "GetPositionInfo",
                "<InstanceID>0</InstanceID>",
                SOAP_TIMEOUT,
            )
            .await?;
        let track_nr = extract_xml_element_text(&xml, "Track")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let track_uri = extract_xml_element_text(&xml, "TrackURI").unwrap_or_default();
        let rel_time_ms = extract_xml_element_text(&xml, "RelTime")
            .map(|s| parse_upnp_duration_ms(&s))
            .unwrap_or(0);
        let track_duration_ms = extract_xml_element_text(&xml, "TrackDuration")
            .map(|s| parse_upnp_duration_ms(&s))
            .unwrap_or(0);
        Ok(PositionInfo {
            track_nr,
            track_uri,
            rel_time_ms,
            track_duration_ms,
        })
    }

    async fn soap_call(
        &self,
        ip: IpAddr,
        path: SoapPath,
        action: &str,
        inner_args: &str,
        timeout: Duration,
    ) -> Result<String, SpeakerError> {
        self.soap_call_raw(ip, path, action, inner_args, timeout)
            .await
            .map_err(SoapFailure::into_speaker_error)
    }

    async fn soap_call_raw(
        &self,
        ip: IpAddr,
        path: SoapPath,
        action: &str,
        inner_args: &str,
        timeout: Duration,
    ) -> Result<String, SoapFailure> {
        let url = self
            .policy
            .build_url(ip, path)
            .map_err(SoapFailure::Policy)?;
        let urn = path.service_urn();
        let envelope = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
             <s:Body><u:{action} xmlns:u=\"{urn}\">{inner_args}</u:{action}></s:Body>\
             </s:Envelope>"
        );
        let soap_action = format!("\"{urn}#{action}\"");
        let resp = self
            .http
            .post(&url)
            .timeout(timeout)
            .header("content-type", "text/xml; charset=\"utf-8\"")
            .header("soapaction", soap_action)
            .body(envelope)
            .send()
            .await
            .map_err(|_| SoapFailure::Transport("speaker did not respond".to_owned()))?;
        let status = resp.status();
        let bytes = read_capped(resp, MAX_SOAP_BODY_BYTES)
            .await
            .map_err(|_| SoapFailure::Transport("speaker XML response unreadable".to_owned()))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if !status.is_success() {
            let raw_code = extract_xml_element_text(&text, "errorCode").unwrap_or_default();
            let code: String = raw_code
                .chars()
                .filter(char::is_ascii_digit)
                .take(8)
                .collect();
            let message = if code.is_empty() {
                format!("speaker rejected {action} (HTTP {})", status.as_u16())
            } else {
                format!("speaker rejected {action} (UPnP error {code})")
            };
            return Err(SoapFailure::Fault {
                http_status: status.as_u16(),
                message,
            });
        }
        Ok(text)
    }
}

enum SoapFailure {
    Policy(SpeakerError),
    Transport(String),
    Fault { http_status: u16, message: String },
}

impl SoapFailure {
    fn into_speaker_error(self) -> SpeakerError {
        match self {
            Self::Policy(err) => err,
            Self::Transport(msg) | Self::Fault { message: msg, .. } => {
                SpeakerError::Unreachable(msg)
            }
        }
    }
}

/// Parse UPnP `H:MM:SS` into milliseconds using saturating arithmetic.
#[must_use]
pub fn parse_upnp_duration_ms(raw: &str) -> u64 {
    let mut parts = raw.trim().split(':');
    let Some(h) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
        return 0;
    };
    let Some(m) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
        return 0;
    };
    let Some(s) = parts
        .next()
        .and_then(|v| v.split('.').next())
        .and_then(|v| v.parse::<u64>().ok())
    else {
        return 0;
    };
    h.saturating_mul(3600)
        .saturating_add(m.saturating_mul(60))
        .saturating_add(s)
        .saturating_mul(1000)
}

/// Extract text content of the first XML element matching local name `tag`.
/// Automatically unescapes XML entities via `quick-xml` (critical for
/// `<ZoneGroupState>` which embeds escaped XML inside its text node!).
#[must_use]
pub fn extract_xml_element_text(xml: &str, tag: &str) -> Option<String> {
    use quick_xml::Reader;
    use quick_xml::escape::resolve_predefined_entity;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(xml);
    let mut inside = false;
    let mut buf = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref() == tag {
                    inside = true;
                    buf.clear();
                }
            }
            Ok(Event::Text(e)) if inside => {
                buf.push_str(&e);
            }
            Ok(Event::GeneralRef(reference)) if inside => match reference.resolve_char_ref() {
                Ok(Some(ch)) => buf.push(ch),
                Ok(None) => {
                    if let Some(value) = resolve_predefined_entity(&reference) {
                        buf.push_str(value);
                    }
                }
                Err(_) => {}
            },
            Ok(Event::CData(e)) if inside => {
                buf.push_str(&e);
            }
            Ok(Event::End(e)) if inside && e.local_name().as_ref() == tag => {
                return Some(buf);
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_only_port_1400_enforces_strict_ssrf_boundaries() {
        let policy = LanOnlyPort1400;
        // Admitted private RFC 1918 and IPv6 ULA addresses:
        for ok in [
            "10.0.0.5",
            "172.16.0.10",
            "172.31.255.254",
            "192.168.1.42",
            "::ffff:192.168.1.42",
            "fd12:3456:789a::1",
        ] {
            let ip: IpAddr = ok.parse().unwrap();
            let url = policy
                .build_url(ip, SoapPath::AvTransport)
                .unwrap_or_else(|e| panic!("expected {ok} allowed: {e}"));
            assert!(url.starts_with("http://"), "{url}");
            assert!(
                url.contains(":1400/MediaRenderer/AVTransport/Control"),
                "{url}"
            );
            assert!(policy.allows_peer_ip(ip), "{ok}");
        }

        // Rejected loopback, metadata, CGNAT, link-local, multicast, unspecified, public:
        for bad in [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "100.100.100.200",
            "100.64.0.1",
            "fd00:ec2::254",
            "fe80::1",
            "0.0.0.0",
            "239.255.255.250",
            "8.8.8.8",
            "203.0.113.10",
            "2001:4860:4860::8888",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(
                policy.build_url(ip, SoapPath::AvTransport).is_err(),
                "{bad} must be rejected"
            );
            assert!(!policy.allows_peer_ip(ip), "{bad} must not pass peer check");
        }
    }

    #[test]
    fn extract_xml_element_text_unescapes_inner_zone_group_state() {
        let soap = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:GetZoneGroupStateResponse xmlns:u="urn:schemas-upnp-org:service:ZoneGroupTopology:1"><CurrentZoneGroupState>&lt;ZoneGroupState&gt;&lt;ZoneGroups&gt;&lt;/ZoneGroups&gt;&lt;/ZoneGroupState&gt;</CurrentZoneGroupState></u:GetZoneGroupStateResponse></s:Body></s:Envelope>"#;
        let inner = extract_xml_element_text(soap, "CurrentZoneGroupState").expect("found");
        assert_eq!(
            inner,
            "<ZoneGroupState><ZoneGroups></ZoneGroups></ZoneGroupState>"
        );
    }
}
