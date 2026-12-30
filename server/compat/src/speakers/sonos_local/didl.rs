//! DIDL-Lite XML builder and strict XML 1.0 escaping for Sonos UPnP queues.
//!
//! Sonos speakers parse `<DIDL-Lite>` metadata embedded inside SOAP XML
//! parameters (`EnqueuedURIMetaData`, `CurrentURIMetaData`). Because the outer
//! SOAP envelope is XML, callers MUST escape the returned DIDL-Lite string a
//! second time when placing it into a SOAP body (`escape_xml(&didl)`).

use crate::speakers::transport::SpeakerTrack;

/// Strip characters illegal in XML 1.0 (`#x00-#x08`, `#x0B`, `#x0C`,
/// `#x0E-#x1F`, `#xFFFE`, `#xFFFF`) and escape XML special characters.
#[must_use]
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        if is_illegal_xml10(ch) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn is_illegal_xml10(ch: char) -> bool {
    let code = ch as u32;
    matches!(code, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0xFFFE | 0xFFFF)
}

/// Format milliseconds as UPnP `H:MM:SS` duration string.
#[must_use]
pub fn format_upnp_duration(duration_ms: u64) -> String {
    let total_secs = duration_ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    format!("{hours}:{mins:02}:{secs:02}")
}

/// Build a single-item `<DIDL-Lite>` document for a queued track.
///
/// The returned XML is single-escaped; embedding it in a SOAP `<EnqueuedURIMetaData>`
/// element requires wrapping it in [`escape_xml`] so the speaker receives valid
/// double-escaped DIDL-Lite.
#[must_use]
pub fn build_didl_lite(track: &SpeakerTrack, media_url: &str, cover_url: Option<&str>) -> String {
    let item_id = escape_xml(&track.item_id);
    let title = escape_xml(&track.title);
    let artist = escape_xml(&track.artist_name);
    let album = escape_xml(&track.album_title);
    let url = escape_xml(media_url);
    let mime = track.delivery_mime();
    let duration_attr = if track.duration_ms > 0 {
        format!(" duration=\"{}\"", format_upnp_duration(track.duration_ms))
    } else {
        String::new()
    };
    let art_tag = cover_url
        .map(|u| format!("<upnp:albumArtURI>{}</upnp:albumArtURI>", escape_xml(u)))
        .unwrap_or_default();

    format!(
        "<DIDL-Lite xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns:r=\"urn:schemas-rinconnetworks-com:metadata-1-0/\" \
         xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\">\
         <item id=\"dn:{item_id}\" parentID=\"dn:queue\" restricted=\"true\">\
         <dc:title>{title}</dc:title>\
         <dc:creator>{artist}</dc:creator>\
         <upnp:album>{album}</upnp:album>\
         {art_tag}\
         <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"http-get:*:{mime}:DLNA.ORG_OP=01;DLNA.ORG_FLAGS=01700000000000000000000000000000\"{duration_attr}>{url}</res>\
         </item></DIDL-Lite>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_xml_strips_illegal_control_chars_and_escapes_entities() {
        let raw = "Rock \x00&\x07 <Roll> \"A\"\x0B'B'\x1F\n\tOK";
        let escaped = escape_xml(raw);
        assert_eq!(
            escaped,
            "Rock &amp; &lt;Roll&gt; &quot;A&quot;&apos;B&apos;\n\tOK"
        );
        // Double escaping for SOAP parameter embeds &amp;amp; cleanly.
        let double = escape_xml(&escaped);
        assert!(double.contains("&amp;amp;"));
        assert!(double.contains("&amp;lt;Roll&amp;gt;"));
    }

    #[test]
    fn didl_lite_includes_metadata_art_and_duration() {
        let track = SpeakerTrack {
            item_id: "item-1".to_owned(),
            track_id: "t1".to_owned(),
            title: "Tom & Jerry <Live>".to_owned(),
            artist_name: "10cc".to_owned(),
            album_id: "a1".to_owned(),
            album_title: "Sheet Music".to_owned(),
            duration_ms: 215_000,
            format: "flac".to_owned(),
            codec: "flac".to_owned(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            bit_rate: None,
            cover_available: true,
            converted: false,
            target_rate: 44_100,
            target_bits: 16,
        };
        let didl = build_didl_lite(
            &track,
            "http://192.168.1.10:4533/sonos/s/s1/media/item-1.flac?t=abc&v=1",
            Some("http://192.168.1.10:4533/sonos/s/s1/cover/item-1?t=def"),
        );
        assert!(didl.contains("<dc:title>Tom &amp; Jerry &lt;Live&gt;</dc:title>"));
        assert!(didl.contains("duration=\"0:03:35\""));
        assert!(didl.contains("protocolInfo=\"http-get:*:audio/flac:"));
        assert!(didl.contains("?t=abc&amp;v=1"));
        assert!(didl.contains("<upnp:albumArtURI>http://192.168.1.10:4533/sonos/s/s1/cover/item-1?t=def</upnp:albumArtURI>"));
    }
}
