//! Pure rules for artist, album and purchase data: release type filtering,
//! external links, edition ranking, tracklist extraction,
//! and the store table behind "where to buy".

use std::collections::{BTreeMap, HashSet};

use droppedneedle_kernel::text::is_placeholder_artist_mbid;
use droppedneedle_providers::degradation::{DegradationContext, IntegrationStatus};
use droppedneedle_providers::musicbrainz::{ArtistCreditName, MbRelease, Relation};

use super::models::{
    AlbumTrack, ExternalLink, PurchaseKind, PurchaseLink, ServiceStatus, SourceStatus,
};

/// MusicBrainz `/v/` artist UUID, hidden from catalog search headlines alongside
/// MusicBrainz's special-purpose placeholder artists. Kept out of
/// `PLACEHOLDER_ARTIST_MBIDS` because `/v/` is a real group.
const V_ARTIST_MBID: &str = "41ece0f7-91f6-4c87-982c-3a39c5a02586";

/// Names filtered the same way.
const FILTERED_ARTIST_NAMES: [&str; 3] = ["various artists", "[unknown]", "/v/"];

/// Secondary types hidden when no secondary filter applies.
const DEFAULT_EXCLUDED_SECONDARY: [&str; 7] = [
    "compilation",
    "live",
    "remix",
    "soundtrack",
    "dj-mix",
    "mixtape/street",
    "demo",
];

/// Whether an artist search hit is a placeholder artist.
pub fn is_filtered_artist(mbid: &str, name: &str) -> bool {
    is_placeholder_artist_mbid(mbid)
        || mbid.trim().eq_ignore_ascii_case(V_ARTIST_MBID)
        || FILTERED_ARTIST_NAMES.contains(&name.trim().to_lowercase().as_str())
}

/// Lowercase, trimmed set of preference values.
pub fn type_set(values: &[String]) -> HashSet<String> {
    values
        .iter()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

/// The release-type policy. A primary filter keeps only listed primary types.
/// A secondary filter keeps release groups only when every listed secondary
/// type on the group is included, and groups with none only when `studio` is
/// included. Without a secondary filter, the default exclusions apply unless
/// the caller turned them off.
pub fn should_include_release(
    primary_type: Option<&str>,
    secondary_types: &[String],
    included_primary: Option<&HashSet<String>>,
    included_secondary: Option<&HashSet<String>>,
    default_exclusions: bool,
) -> bool {
    if let Some(primary_filter) = included_primary {
        let primary = primary_type.unwrap_or("").trim().to_lowercase();
        if !primary_filter.contains(&primary) {
            return false;
        }
    }
    let secondary: HashSet<String> = secondary_types
        .iter()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .collect();
    match included_secondary {
        None => {
            !default_exclusions
                || secondary
                    .iter()
                    .all(|value| !DEFAULT_EXCLUDED_SECONDARY.contains(&value.as_str()))
        }
        Some(filter) if secondary.is_empty() => filter.contains("studio"),
        Some(filter) => secondary.iter().all(|value| filter.contains(value)),
    }
}

/// `Album + Live, Compilation` style label for search hits.
pub fn type_info(primary_type: Option<&str>, secondary_types: &[String]) -> Option<String> {
    let primary = primary_type.unwrap_or("");
    if secondary_types.is_empty() {
        return (!primary.is_empty()).then(|| primary.to_owned());
    }
    Some(format!("{primary} + {}", secondary_types.join(", ")))
}

/// Leading year of a MusicBrainz date.
pub fn year_of(date: Option<&str>) -> Option<i32> {
    droppedneedle_providers::musicbrainz::parse_year(date)
}

/// First credited artist: credited name (canonical name as fallback) and
/// MBID.
pub fn first_credit(credit: &[ArtistCreditName]) -> (String, String) {
    match credit.first() {
        Some(entry) => {
            let name = if entry.name.is_empty() {
                entry.artist.name.clone()
            } else {
                entry.name.clone()
            };
            let name = if name.is_empty() {
                "Unknown Artist".to_owned()
            } else {
                name
            };
            (name, entry.artist.id.clone())
        }
        None => ("Unknown Artist".to_owned(), String::new()),
    }
}

/// The whole credit as printed: each name plus its join phrase.
pub fn full_credit(credit: &[ArtistCreditName]) -> String {
    let mut text = String::new();
    for entry in credit {
        let name = if entry.name.is_empty() {
            &entry.artist.name
        } else {
            &entry.name
        };
        text.push_str(name);
        text.push_str(&entry.joinphrase);
    }
    text.trim().to_owned()
}

/// URL host patterns and the label and category they map to.
const PLATFORM_PATTERNS: [(&str, &str, &str); 17] = [
    ("instagram.com", "Instagram", "social"),
    ("twitter.com", "Twitter", "social"),
    ("x.com", "Twitter", "social"),
    ("facebook.com", "Facebook", "social"),
    ("youtube.com", "YouTube", "music"),
    ("youtu.be", "YouTube", "music"),
    ("spotify.com", "Spotify", "music"),
    ("deezer.com", "Deezer", "music"),
    ("apple.com/music", "Apple Music", "music"),
    ("music.apple.com", "Apple Music", "music"),
    ("tidal.com", "Tidal", "music"),
    ("amazon.com", "Amazon", "music"),
    ("bandcamp.com", "Bandcamp", "music"),
    ("soundcloud.com", "SoundCloud", "music"),
    ("last.fm", "Last.fm", "info"),
    ("lastfm.", "Last.fm", "info"),
    ("wikipedia.org", "Wikipedia", "info"),
];

/// Relationship types and the label and category they map to when no URL
/// pattern matched.
const LINK_TYPE_LABELS: [(&str, &str, &str); 9] = [
    ("official homepage", "Official Website", "info"),
    ("wikipedia", "Wikipedia", "info"),
    ("last.fm", "Last.fm", "info"),
    ("bandcamp", "Bandcamp", "music"),
    ("youtube", "YouTube", "music"),
    ("soundcloud", "SoundCloud", "music"),
    ("instagram", "Instagram", "social"),
    ("twitter", "Twitter", "social"),
    ("facebook", "Facebook", "social"),
];

/// Labels shown on artist pages.
const ALLOWED_LABELS: [&str; 14] = [
    "Spotify",
    "Apple Music",
    "YouTube",
    "Bandcamp",
    "SoundCloud",
    "Deezer",
    "Tidal",
    "Amazon",
    "Instagram",
    "Twitter",
    "Facebook",
    "Official Website",
    "Wikipedia",
    "Last.fm",
];

/// Known links from an artist's URL relationships, one per label, in
/// MusicBrainz order.
pub fn external_links(relations: &[Relation]) -> Vec<ExternalLink> {
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for relation in relations {
        let Some(url) = relation.url.as_ref().map(|url| url.resource.trim()) else {
            continue;
        };
        let lowered = url.to_lowercase();
        if !(lowered.starts_with("https://") || lowered.starts_with("http://")) {
            // Only web links are rendered as links; other schemes are
            // dropped rather than handed to the browser.
            continue;
        }
        let (label, category) = PLATFORM_PATTERNS
            .iter()
            .find(|(pattern, _, _)| lowered.contains(pattern))
            .map(|(_, label, category)| (*label, *category))
            .or_else(|| {
                LINK_TYPE_LABELS
                    .iter()
                    .find(|(rel_type, _, _)| *rel_type == relation.rel_type)
                    .map(|(_, label, category)| (*label, *category))
            })
            .unwrap_or(("", "other"));
        if !ALLOWED_LABELS.contains(&label) || !seen.insert(label) {
            continue;
        }
        links.push(ExternalLink {
            link_type: relation.rel_type.clone(),
            url: url.to_owned(),
            label: label.to_owned(),
            category: category.to_owned(),
        });
    }
    links
}

/// The Wikidata id and the first Wikipedia-or-Wikidata URL from an
/// artist's URL relationships.
pub fn wiki_info(relations: &[Relation]) -> (Option<String>, Option<String>) {
    let mut wikidata_id = None;
    let mut wiki_url = None;
    for relation in relations {
        let Some(url) = relation.url.as_ref().map(|url| url.resource.as_str()) else {
            continue;
        };
        if relation.rel_type == "wikidata" && wikidata_id.is_none() {
            wikidata_id = droppedneedle_providers::wikidata::extract_wikidata_id(url);
        }
        if (relation.rel_type == "wikipedia" || relation.rel_type == "wikidata")
            && wiki_url.is_none()
        {
            wiki_url = Some(url.to_owned());
        }
    }
    (wikidata_id, wiki_url)
}

/// A release group's releases ranked to pick a display edition: official
/// releases (or all, when none are official), worldwide releases first,
/// physical packaging last, then by id for stability.
pub fn ranked_releases(releases: &[MbRelease]) -> Vec<&MbRelease> {
    let official: Vec<&MbRelease> = releases
        .iter()
        .filter(|release| release.status.as_deref() == Some("Official"))
        .collect();
    let mut ranked = if official.is_empty() {
        releases.iter().collect()
    } else {
        official
    };
    ranked.sort_by(|left, right| {
        release_rank(left)
            .cmp(&release_rank(right))
            .then_with(|| left.id.cmp(&right.id))
    });
    ranked
}

fn release_rank(release: &MbRelease) -> u8 {
    let packaging = release.packaging.as_deref().unwrap_or("").to_lowercase();
    if release
        .country
        .as_deref()
        .unwrap_or("")
        .eq_ignore_ascii_case("XW")
    {
        0
    } else if ["vinyl", "cassette", "gatefold"]
        .iter()
        .any(|keyword| packaging.contains(keyword))
    {
        2
    } else {
        1
    }
}

/// Tracks across all media of one release.
pub fn media_track_count(release: &MbRelease) -> u32 {
    release
        .media
        .iter()
        .map(|medium| medium.track_count.unwrap_or(0))
        .sum()
}

/// The tracklist of one release and its total length in milliseconds.
pub fn extract_tracks(release: &MbRelease) -> (Vec<AlbumTrack>, u64) {
    let mut tracks = Vec::new();
    let mut total = 0u64;
    for (index, medium) in release.media.iter().enumerate() {
        let disc_number = medium
            .position
            .unwrap_or(u32::try_from(index + 1).unwrap_or(1));
        for track in &medium.tracks {
            let length = track.length_ms();
            total += length.unwrap_or(0);
            let position = track
                .position
                .or_else(|| {
                    track
                        .number
                        .as_deref()
                        .and_then(|number| number.parse().ok())
                })
                .unwrap_or(0);
            tracks.push(AlbumTrack {
                position,
                title: track.display_title().unwrap_or("Unknown").to_owned(),
                disc_number,
                length,
                recording_id: track
                    .recording
                    .as_ref()
                    .map(|recording| recording.id.clone()),
                release_track_id: Some(track.id.clone()),
                media_format: medium.format.clone(),
            });
        }
    }
    (tracks, total)
}

/// The first label name on a release.
pub fn first_label(release: &MbRelease) -> Option<String> {
    release
        .label_info
        .iter()
        .find_map(|info| info.label.as_ref()?.name.clone())
}

/// The degraded sources of one page build, for `service_status`.
pub fn service_status(context: &DegradationContext) -> ServiceStatus {
    let summary: BTreeMap<String, SourceStatus> = context
        .degraded_summary()
        .into_iter()
        .filter_map(|(source, status)| match status {
            IntegrationStatus::Ok => None,
            IntegrationStatus::Degraded => Some((source.to_owned(), SourceStatus::Degraded)),
            IntegrationStatus::Error => Some((source.to_owned(), SourceStatus::Error)),
        })
        .collect();
    (!summary.is_empty()).then_some(summary)
}

// ---------------------------------------------------------------------------
// Purchase links
// ---------------------------------------------------------------------------

/// Release relationship types that are purchase or download links.
pub const RELEASE_STORE_RELATIONS: [&str; 4] = [
    "purchase for download",
    "purchase for mail-order",
    "download for free",
    "amazon asin",
];

/// Artist relationship types that are the artist's own store pages.
pub const ARTIST_STORE_RELATIONS: [&str; 3] = [
    "bandcamp",
    "purchase for download",
    "purchase for mail-order",
];

/// Bandcamp first, specialist stores next, large storefronts last.
const STORE_ORDER: [&str; 8] = [
    "bandcamp",
    "qobuz",
    "beatport",
    "hdtracks",
    "junodownload",
    "7digital",
    "itunes",
    "amazon",
];

/// Display name for a known store key.
pub fn store_label(store: &str) -> Option<&'static str> {
    Some(match store {
        "bandcamp" => "Bandcamp",
        "qobuz" => "Qobuz",
        "beatport" => "Beatport",
        "hdtracks" => "HDtracks",
        "junodownload" => "Juno Download",
        "7digital" => "7digital",
        "itunes" => "iTunes / Apple Music",
        "amazon" => "Amazon",
        _ => return None,
    })
}

/// Host of a URL, lowercase, without credentials or port.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    host.split(':').next().unwrap_or("").to_lowercase()
}

/// Store key for a URL.
pub fn store_for(url: &str) -> &'static str {
    let host = host_of(url);
    if host.ends_with("bandcamp.com") {
        "bandcamp"
    } else if host.contains("qobuz.com") {
        "qobuz"
    } else if host.contains("beatport.com") {
        "beatport"
    } else if host.contains("hdtracks.com") {
        "hdtracks"
    } else if host.contains("junodownload.com") {
        "junodownload"
    } else if host.contains("7digital.com") {
        "7digital"
    } else if matches!(
        host.as_str(),
        "music.apple.com" | "itunes.apple.com" | "geo.music.apple.com"
    ) {
        "itunes"
    } else if format!(".{host}").contains(".amazon.") || host.starts_with("amazon.") {
        "amazon"
    } else {
        "other"
    }
}

/// One link from a URL relationship, when it is an allowed store type,
/// still current, and an http(s) URL.
pub fn purchase_link(relation: &Relation, allowed: &[&str]) -> Option<PurchaseLink> {
    if !allowed.contains(&relation.rel_type.as_str()) || relation.ended {
        return None;
    }
    let url = relation.url.as_ref()?.resource.trim();
    let lowered = url.to_ascii_lowercase();
    if !(lowered.starts_with("https://") || lowered.starts_with("http://")) {
        return None;
    }
    let kind = match relation.rel_type.as_str() {
        "purchase for mail-order" | "amazon asin" => PurchaseKind::Physical,
        "download for free" => PurchaseKind::Free,
        _ => PurchaseKind::Digital,
    };
    let store = store_for(url);
    let label = store_label(store).map_or_else(|| host_of(url), str::to_owned);
    Some(PurchaseLink {
        store: store.to_owned(),
        label: if label.is_empty() {
            "Store".to_owned()
        } else {
            label
        },
        url: url.to_owned(),
        kind,
    })
}

/// Sort links into store order, then by label.
pub fn sort_links(links: &mut [PurchaseLink]) {
    links.sort_by_key(|link| {
        let rank = STORE_ORDER
            .iter()
            .position(|store| *store == link.store)
            .unwrap_or(STORE_ORDER.len());
        (rank, link.label.to_lowercase())
    });
}

/// Percent-encode a search term the way `quote_plus` does.
pub fn quote_plus(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b' ' => encoded.push('+'),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// The covers route for a release group, or `None` when the id is not an
/// MBID.
pub fn release_group_cover_url(release_group_mbid: &str) -> Option<String> {
    droppedneedle_providers::musicbrainz::is_valid_mbid(release_group_mbid).then(|| {
        format!(
            "/api/v3/covers/release-group/{}?size=500",
            release_group_mbid.trim().to_ascii_lowercase()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only web links reach a page: an external or purchase link with a
    /// `javascript:` or odd scheme is dropped.
    #[test]
    fn only_web_links_are_kept() {
        let relations: Vec<Relation> = serde_json::from_value(serde_json::json!([
            {"type": "official homepage", "type-id": "x", "url": {"resource": "javascript:alert(1)"}},
            {"type": "wikipedia", "type-id": "y", "url": {"resource": "https://en.wikipedia.org/wiki/Radiohead"}},
        ]))
        .unwrap();
        let links = external_links(&relations);
        assert_eq!(links.len(), 1, "external links");
        assert_eq!(links[0].label, "Wikipedia", "external links");

        let relations: Vec<Relation> = serde_json::from_value(serde_json::json!([
            {"type": "purchase for download", "type-id": "x", "url": {"resource": "httpx://store.example/a"}},
            {"type": "purchase for download", "type-id": "x", "url": {"resource": "https://store.example/a"}},
        ]))
        .unwrap();
        let kept: Vec<_> = relations
            .iter()
            .filter_map(|relation| purchase_link(relation, &["purchase for download"]))
            .collect();
        assert_eq!(kept.len(), 1, "purchase links");
        assert_eq!(kept[0].url, "https://store.example/a", "purchase links");
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn should_include_release_requires_every_secondary_type_to_be_enabled() {
        let primary = type_set(&strings(&["album"]));
        let studio_and_compilation = type_set(&strings(&["studio", "compilation"]));
        let studio_compilation_live = type_set(&strings(&["studio", "compilation", "live"]));
        let compilation_only = type_set(&strings(&["compilation"]));

        // Single secondary type allowed/excluded.
        assert!(should_include_release(
            Some("Album"),
            &strings(&["Compilation"]),
            Some(&primary),
            Some(&studio_and_compilation),
            true,
        ));
        assert!(!should_include_release(
            Some("Album"),
            &strings(&["Live"]),
            Some(&primary),
            Some(&studio_and_compilation),
            true,
        ));

        // Multi-secondary group is excluded if any secondary type is disabled,
        // even when another listed secondary type is enabled.
        assert!(!should_include_release(
            Some("Album"),
            &strings(&["Live", "Compilation"]),
            Some(&primary),
            Some(&studio_and_compilation),
            true,
        ));
        assert!(should_include_release(
            Some("Album"),
            &strings(&["Live", "Compilation"]),
            Some(&primary),
            Some(&studio_compilation_live),
            true,
        ));

        // Groups without secondary types are governed by "studio".
        assert!(should_include_release(
            Some("Album"),
            &[],
            Some(&primary),
            Some(&studio_and_compilation),
            true,
        ));
        assert!(!should_include_release(
            Some("Album"),
            &[],
            Some(&primary),
            Some(&compilation_only),
            true,
        ));

        // Without an explicit secondary filter, default exclusions apply unless disabled.
        assert!(should_include_release(
            Some("Album"),
            &[],
            Some(&primary),
            None,
            true,
        ));
        assert!(!should_include_release(
            Some("Album"),
            &strings(&["Live", "Audio drama"]),
            Some(&primary),
            None,
            true,
        ));
        assert!(should_include_release(
            Some("Album"),
            &strings(&["Live", "Compilation"]),
            Some(&primary),
            None,
            false,
        ));
    }
}
