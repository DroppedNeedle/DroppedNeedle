//! Local LAN Sonos discovery: bounded SSDP M-SEARCH + manual seed IPs +
//! `ZoneGroupTopology` XML expansion.
//!
//! SSDP multicast (`239.255.255.250:1900`) runs for at most [`SSDP_WINDOW`]
//! (1.5 s) and fails gracefully on Docker bridge networks where multicast is
//! blocked, falling back to any admin-configured `local_seed_ips`. Querying a
//! single reachable Sonos speaker via `GetZoneGroupState` discovers the entire
//! household topology, filtering out `Invisible="1"` satellites (Sub, stereo
//! pair right channels, home-theater surrounds) and inferring S1 vs S2 firmware
//! generations.

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use droppedneedle_kernel::http_client::literal_ip;
use quick_xml::Reader;
use quick_xml::events::Event;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use super::soap::{SoapClient, SoapPath, TargetPolicy, extract_xml_element_text};
use crate::speakers::transport::{
    RoomGeneration, RoomMember, SpeakerError, SpeakerRoom, SpeakerTransportKind,
};

/// Maximum duration spent listening for SSDP replies.
const SSDP_WINDOW: Duration = Duration::from_millis(1500);

/// Maximum number of UDP replies read during one SSDP scan.
const MAX_SSDP_PACKETS: usize = 64;

const SSDP_MULTICAST_ADDR: SocketAddrV4 =
    SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

const SSDP_MSEARCH: &[u8] = b"M-SEARCH * HTTP/1.1\r\n\
HOST: 239.255.255.250:1900\r\n\
MAN: \"ssdp:discover\"\r\n\
MX: 1\r\n\
ST: urn:schemas-upnp-org:device:ZonePlayer:1\r\n\r\n";

/// Discover all visible Sonos LAN rooms via SSDP + configured seed IPs.
pub async fn discover_rooms(
    soap: &SoapClient,
    seed_ips: &[IpAddr],
    ssdp_enabled: bool,
) -> Result<Vec<SpeakerRoom>, SpeakerError> {
    let mut candidates: Vec<IpAddr> = Vec::new();
    let mut seen_ips: HashSet<IpAddr> = HashSet::new();

    for &ip in seed_ips {
        let canon = ip.to_canonical();
        if soap
            .policy()
            .build_url(canon, SoapPath::ZoneGroupTopology)
            .is_ok()
            && seen_ips.insert(canon)
        {
            candidates.push(canon);
        }
    }

    if ssdp_enabled {
        let found = ssdp_probe(soap.policy().as_ref()).await;
        for ip in found {
            let canon = ip.to_canonical();
            if seen_ips.insert(canon) {
                candidates.push(canon);
            }
        }
    }

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let mut groups_by_coord: BTreeMap<String, SpeakerRoom> = BTreeMap::new();
    let mut covered_ips: HashSet<IpAddr> = HashSet::new();

    for ip in candidates {
        if covered_ips.contains(&ip) {
            continue;
        }
        let Ok(soap_xml) = soap.get_zone_group_state(ip).await else {
            continue;
        };
        let Some(inner_xml) = extract_xml_element_text(&soap_xml, "CurrentZoneGroupState") else {
            continue;
        };
        let parsed = parse_zone_group_state(&inner_xml, soap.policy().as_ref());
        for mut room in parsed {
            // If any member has Unknown generation, try /xml/device_description.xml once.
            for member in &mut room.members {
                if let Some(ip_str) = &member.ip
                    && let Ok(member_ip) = ip_str.parse::<IpAddr>()
                {
                    covered_ips.insert(member_ip.to_canonical());
                    if member.generation == RoomGeneration::Unknown
                        && let Ok(desc_xml) = soap.get_device_description(member_ip).await
                    {
                        member.generation = parse_device_description_generation(&desc_xml);
                    }
                }
            }
            recompute_room_generation(&mut room);
            groups_by_coord.insert(room.coordinator_id.clone(), room);
        }
    }

    let mut rooms: Vec<SpeakerRoom> = groups_by_coord.into_values().collect();
    rooms.sort_by_key(|r| r.name.to_lowercase());
    Ok(rooms)
}

/// Send one bounded SSDP M-SEARCH and collect validated literal speaker IPs.
async fn ssdp_probe(policy: &dyn TargetPolicy) -> Vec<IpAddr> {
    let Ok(std_sock) = build_ssdp_socket() else {
        return Vec::new();
    };
    let Ok(sock) = UdpSocket::from_std(std_sock) else {
        return Vec::new();
    };
    if sock
        .send_to(SSDP_MSEARCH, SocketAddr::V4(SSDP_MULTICAST_ADDR))
        .await
        .is_err()
    {
        return Vec::new();
    }

    let deadline = tokio::time::Instant::now() + SSDP_WINDOW;
    let mut buf = [0u8; 2048];
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    for _ in 0..MAX_SSDP_PACKETS {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok(Ok((len, _peer))) = tokio::time::timeout(remaining, sock.recv_from(&mut buf)).await
        else {
            break;
        };
        let packet = String::from_utf8_lossy(&buf[..len]);
        if let Some(ip) = extract_ssdp_location_ip(&packet, policy)
            && seen.insert(ip)
        {
            found.push(ip);
        }
    }
    found
}

fn build_ssdp_socket() -> std::io::Result<std::net::UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_nonblocking(true)?;
    sock.set_multicast_ttl_v4(2)?;
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
    sock.bind(&bind_addr.into())?;
    Ok(sock.into())
}

/// Extract a validated literal speaker IP from an SSDP response's `LOCATION:` header.
#[must_use]
pub fn extract_ssdp_location_ip(packet: &str, policy: &dyn TargetPolicy) -> Option<IpAddr> {
    // Only trust ZonePlayer / Sonos responses.
    let upper = packet.to_ascii_uppercase();
    if !upper.contains("SONOS") && !upper.contains("ZONEPLAYER") {
        return None;
    }
    for line in packet.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("location") {
            let url = reqwest::Url::parse(value.trim()).ok()?;
            let ip = literal_ip(&url)?.to_canonical();
            if policy.build_url(ip, SoapPath::ZoneGroupTopology).is_ok() {
                return Some(ip);
            }
        }
    }
    None
}

/// Parse the inner XML of `CurrentZoneGroupState` into visible [`SpeakerRoom`]s.
///
/// Filters out `Invisible="1"` satellites (Subs, surround speakers, bonded
/// stereo right channels) and rejects any member whose `Location` does not
/// carry a policy-admitted literal IP address.
#[must_use]
pub fn parse_zone_group_state(inner_xml: &str, policy: &dyn TargetPolicy) -> Vec<SpeakerRoom> {
    let mut reader = Reader::from_str(inner_xml);
    let mut rooms = Vec::new();
    let mut current_coordinator: Option<String> = None;
    let mut current_members: Vec<RoomMember> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == "ZoneGroup" => {
                current_coordinator = attr_str(&e, "Coordinator");
                current_members.clear();
            }
            Ok(Event::Start(e) | Event::Empty(e))
                if e.local_name().as_ref() == "ZoneGroupMember" =>
            {
                if current_coordinator.is_none() {
                    continue;
                }
                if attr_str(&e, "Invisible").as_deref() == Some("1") {
                    continue;
                }
                let Some(uuid) = attr_str(&e, "UUID").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Some(name) = attr_str(&e, "ZoneName").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let ip = attr_str(&e, "Location")
                    .and_then(|loc| reqwest::Url::parse(&loc).ok())
                    .and_then(|url| literal_ip(&url))
                    .map(|ip| ip.to_canonical())
                    .filter(|&ip| policy.build_url(ip, SoapPath::AvTransport).is_ok());
                let Some(valid_ip) = ip else {
                    continue;
                };
                let generation = infer_generation(
                    attr_str(&e, "SWGen").as_deref(),
                    attr_str(&e, "SoftwareVersion").as_deref(),
                );
                let is_coordinator = current_coordinator.as_deref() == Some(uuid.as_str());
                current_members.push(RoomMember {
                    id: uuid,
                    name,
                    ip: Some(valid_ip.to_string()),
                    generation,
                    is_coordinator,
                });
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "ZoneGroup" => {
                if let Some(coord_id) = current_coordinator.take()
                    && !current_members.is_empty()
                    && let Some(coord) = current_members.iter().find(|m| m.id == coord_id).cloned()
                {
                    let display_name = if current_members.len() > 1 {
                        format!("{} + {}", coord.name, current_members.len() - 1)
                    } else {
                        coord.name.clone()
                    };
                    let mut room = SpeakerRoom {
                        id: format!("lan:{coord_id}"),
                        transport: SpeakerTransportKind::SonosLan,
                        name: display_name,
                        coordinator_id: coord_id,
                        coordinator_ip: coord.ip.clone(),
                        members: std::mem::take(&mut current_members),
                        playing: false,
                        can_group: true,
                        generation: None,
                        max_bit_depth: 16,
                    };
                    recompute_room_generation(&mut room);
                    rooms.push(room);
                }
                current_members.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    rooms
}

fn recompute_room_generation(room: &mut SpeakerRoom) {
    if room.members.is_empty() {
        room.generation = None;
        room.max_bit_depth = 16;
        return;
    }
    let all_s2 = room
        .members
        .iter()
        .all(|m| m.generation == RoomGeneration::S2);
    let any_s1 = room
        .members
        .iter()
        .any(|m| m.generation == RoomGeneration::S1);
    if all_s2 {
        room.generation = Some("S2".to_owned());
        room.max_bit_depth = 24;
    } else if any_s1 {
        room.generation = Some("S1".to_owned());
        room.max_bit_depth = 16;
    } else {
        room.generation = None;
        room.max_bit_depth = 16;
    }
}

/// Infer S1 vs S2 generation from `SWGen` attribute or `SoftwareVersion`
/// (`SWGen="2"` or major >= 58 => S2; `SWGen="1"` or major < 58 => S1).
#[must_use]
pub fn infer_generation(sw_gen: Option<&str>, software_version: Option<&str>) -> RoomGeneration {
    if let Some(gen_str) = sw_gen {
        match gen_str.trim() {
            "2" => return RoomGeneration::S2,
            "1" => return RoomGeneration::S1,
            _ => {}
        }
    }
    if let Some(ver) = software_version
        && let Some(major) = ver
            .trim()
            .split('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
    {
        if major >= 58 {
            return RoomGeneration::S2;
        }
        if major > 0 {
            return RoomGeneration::S1;
        }
    }
    RoomGeneration::Unknown
}

/// Parse `<swGen>` or `<softwareVersion>` from `/xml/device_description.xml`.
#[must_use]
pub fn parse_device_description_generation(xml: &str) -> RoomGeneration {
    let sw_gen = extract_xml_element_text(xml, "swGen");
    let sw_ver = extract_xml_element_text(xml, "softwareVersion");
    infer_generation(sw_gen.as_deref(), sw_ver.as_deref())
}

fn attr_str(element: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    for attr in element.attributes().flatten() {
        if attr.key.as_ref() == name {
            return quick_xml::escape::unescape(attr.value.as_ref())
                .ok()
                .map(|v| v.into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speakers::sonos_local::soap::LanOnlyPort1400;

    #[test]
    fn parse_zone_group_state_filters_invisible_satellites_and_detects_s1_vs_s2() {
        let xml = r#"
        <ZoneGroupState>
          <ZoneGroups>
            <ZoneGroup Coordinator="RINCON_LIVING">
              <ZoneGroupMember UUID="RINCON_LIVING" Location="http://192.168.1.42:1400/xml/device_description.xml" ZoneName="Living Room" SoftwareVersion="79.1-53290" />
              <ZoneGroupMember UUID="RINCON_SUB" Location="http://192.168.1.49:1400/xml/device_description.xml" ZoneName="Living Room" Invisible="1" SoftwareVersion="79.1-53290" />
              <ZoneGroupMember UUID="RINCON_KITCHEN" Location="http://192.168.1.43:1400/xml/device_description.xml" ZoneName="Kitchen" SoftwareVersion="79.1-53290" />
            </ZoneGroup>
            <ZoneGroup Coordinator="RINCON_STUDIO">
              <ZoneGroupMember UUID="RINCON_STUDIO" Location="http://192.168.1.51:1400/xml/device_description.xml" ZoneName="Studio Play:1" SoftwareVersion="57.20-53030" />
            </ZoneGroup>
            <ZoneGroup Coordinator="RINCON_MIXED">
              <ZoneGroupMember UUID="RINCON_MIXED" Location="http://192.168.1.60:1400/xml/device_description.xml" ZoneName="Patio" SoftwareVersion="79.1-53290" />
              <ZoneGroupMember UUID="RINCON_OLD" Location="http://192.168.1.61:1400/xml/device_description.xml" ZoneName="Garage" SoftwareVersion="57.20-53030" />
            </ZoneGroup>
            <ZoneGroup Coordinator="RINCON_EVIL">
              <ZoneGroupMember UUID="RINCON_EVIL" Location="http://169.254.169.254:1400/xml/device_description.xml" ZoneName="Metadata" SoftwareVersion="79.1-53290" />
            </ZoneGroup>
          </ZoneGroups>
        </ZoneGroupState>"#;

        let rooms = parse_zone_group_state(xml, &LanOnlyPort1400);
        assert_eq!(rooms.len(), 3, "metadata IP must be rejected: {rooms:?}");

        let living = rooms
            .iter()
            .find(|r| r.coordinator_id == "RINCON_LIVING")
            .unwrap();
        assert_eq!(living.name, "Living Room + 1");
        assert_eq!(living.members.len(), 2, "Invisible=1 Sub must be excluded");
        assert_eq!(living.generation.as_deref(), Some("S2"));
        assert_eq!(living.max_bit_depth, 24);

        let studio = rooms
            .iter()
            .find(|r| r.coordinator_id == "RINCON_STUDIO")
            .unwrap();
        assert_eq!(studio.name, "Studio Play:1");
        assert_eq!(studio.generation.as_deref(), Some("S1"));
        assert_eq!(studio.max_bit_depth, 16);

        let mixed = rooms
            .iter()
            .find(|r| r.coordinator_id == "RINCON_MIXED")
            .unwrap();
        assert_eq!(mixed.generation.as_deref(), Some("S1"));
        assert_eq!(
            mixed.max_bit_depth, 16,
            "mixed S1+S2 group must cap at 16-bit"
        );
    }
}
