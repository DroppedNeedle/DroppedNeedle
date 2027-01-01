//! Artist and album page DTOs: the native `/api/v3/artists` and
//! `/api/v3/albums` shapes.
//!
//! Field names match what the pages read. Fields that never carried a value
//! are left out (per-user follow state lives on
//! its own route). Everything is snake_case. Absent means unknown, never
//! zero-filled to look real.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::collections::state::AutoDownloadState;
use crate::local::models::LibraryPlace;
use droppedneedle_kernel::runtime_config::sections::ListenSource;
use droppedneedle_library::matching::model::is_video_format;
use droppedneedle_providers::musicbrainz::is_valid_mbid;

/// The recordings on one displayed album tracklist.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AlbumTrackPopularityRequest {
    /// MusicBrainz recording IDs, across all discs of the edition.
    #[schema(max_items = 1000)]
    pub recording_mbids: Vec<String>,
}

/// ListenBrainz counts for the displayed album tracklist. A recording
/// ListenBrainz has no count for is left out.
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct AlbumTrackPopularityResponse {
    /// Counts keyed by lowercase MusicBrainz recording ID.
    pub recordings: BTreeMap<String, RecordingPopularity>,
}

/// One recording's ListenBrainz counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct RecordingPopularity {
    /// Plays.
    pub listens: u64,
    /// Distinct listeners behind them.
    pub listeners: u64,
}

/// How one optional source fared while a page was built. Sources that
/// answered normally are left out of the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SourceStatus {
    /// The source answered partially, or stale data stood in.
    Degraded,
    /// The source failed; its fields are absent.
    Error,
}

/// Per-source health for one page, keyed by source (`musicbrainz`,
/// `audiodb`, `listenbrainz`, ...). `None` when every source answered.
pub type ServiceStatus = Option<BTreeMap<String, SourceStatus>>;

/// Where a page's core data came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CatalogSource {
    /// MusicBrainz answered.
    Musicbrainz,
    /// MusicBrainz was down; the page was built from the local library.
    Library,
}

/// One external link on an artist page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExternalLink {
    /// MusicBrainz relationship type (`official homepage`, `bandcamp`, ...).
    #[serde(rename = "type")]
    pub link_type: String,
    /// The URL.
    pub url: String,
    /// Display label (`Bandcamp`, `Wikipedia`, ...).
    pub label: String,
    /// `music`, `social`, `info` or `other`.
    pub category: String,
}

/// An artist's life span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LifeSpan {
    /// Begin date, partial shapes allowed (`1991`, `1991-06`).
    pub begin: Option<String>,
    /// End date, partial shapes allowed.
    pub end: Option<String>,
    /// Whether the artist has ended, when MusicBrainz says.
    pub ended: Option<bool>,
}

/// Artist images from TheAudioDB. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistImages {
    /// Thumbnail.
    pub thumb_url: Option<String>,
    /// Fanart.
    pub fanart_url: Option<String>,
    /// Second fanart.
    pub fanart_url_2: Option<String>,
    /// Third fanart.
    pub fanart_url_3: Option<String>,
    /// Fourth fanart.
    pub fanart_url_4: Option<String>,
    /// Wide thumbnail.
    pub wide_thumb_url: Option<String>,
    /// Banner.
    pub banner_url: Option<String>,
    /// Logo.
    pub logo_url: Option<String>,
    /// Clear art.
    pub clearart_url: Option<String>,
    /// Cutout.
    pub cutout_url: Option<String>,
}

/// `GET /artists/{artist_mbid}`: the artist header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtistInfo {
    /// Artist name.
    pub name: String,
    /// Canonical artist MBID (after any MusicBrainz merge redirect).
    pub musicbrainz_id: String,
    /// Disambiguation comment.
    pub disambiguation: Option<String>,
    /// Artist type (`Person`, `Group`, ...).
    #[serde(rename = "type")]
    pub artist_type: Option<String>,
    /// ISO country code.
    pub country: Option<String>,
    /// Life span.
    pub life_span: Option<LifeSpan>,
    /// Up to ten tags, most voted first.
    pub tags: Vec<String>,
    /// Up to ten aliases.
    pub aliases: Vec<String>,
    /// Known streaming, store, social and reference links.
    pub external_links: Vec<ExternalLink>,
    /// Artist images already cached from TheAudioDB. The extended route
    /// fetches them, so a first visit may show none.
    pub images: ArtistImages,
    /// True when the library holds an album credited to this artist with
    /// at least one playable track.
    pub in_library: bool,
    /// True when the artist appears on a library album led by someone else
    /// (a guest or featured credit), whatever they lead themselves.
    pub appears_in_library: bool,
    /// Where the artist stands in the caller's library: theirs when
    /// credited on an album it shows.
    pub place: LibraryPlace,
    /// Albums, newest first, filtered by the release-type preferences.
    pub albums: Vec<ReleaseItem>,
    /// Singles, newest first.
    pub singles: Vec<ReleaseItem>,
    /// EPs, newest first.
    pub eps: Vec<ReleaseItem>,
    /// Release groups MusicBrainz lists for the artist, before filtering.
    pub release_group_count: u64,
    /// Whether the caller follows the artist.
    pub followed: bool,
    /// Whether the caller asked for new releases to download on their own.
    pub auto_download: bool,
    /// Approval state of that ask.
    pub auto_download_state: AutoDownloadState,
    /// Where the page came from.
    pub source: CatalogSource,
    /// Sources that degraded while building the page.
    pub service_status: ServiceStatus,
}

/// `GET /artists/{artist_mbid}/extended`: biography and portrait.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtistExtendedInfo {
    /// Wikipedia introduction.
    pub description: Option<String>,
    /// Portrait from Wikidata/Commons.
    pub image: Option<String>,
    /// Artist images from TheAudioDB, as far as they are cached. A miss
    /// queues a background fetch, so a later call has them.
    pub images: ArtistImages,
}

/// One release group on an artist page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReleaseItem {
    /// Release-group MBID.
    pub id: String,
    /// Title.
    pub title: Option<String>,
    /// Primary type (`Album`, `EP`, `Single`).
    #[serde(rename = "type")]
    pub release_type: Option<String>,
    /// First release date.
    pub first_release_date: Option<String>,
    /// First release year.
    pub year: Option<i32>,
    /// True when the library holds this album.
    pub in_library: bool,
    /// Where it stands in the caller's library.
    pub place: LibraryPlace,
    /// The copy the server holds, to link to and Add, when it holds one.
    pub local_album_id: Option<String>,
    /// True when an acquisition request is open for it.
    pub requested: bool,
}

/// `GET /artists/{artist_mbid}/releases`: one page of the discography,
/// filtered by the release-type preferences. Pages run across albums, then
/// EPs, then singles, each newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtistReleases {
    /// Albums on this page.
    pub albums: Vec<ReleaseItem>,
    /// Singles on this page.
    pub singles: Vec<ReleaseItem>,
    /// EPs on this page.
    pub eps: Vec<ReleaseItem>,
    /// Echoed offset.
    pub offset: u32,
    /// Echoed page size.
    pub limit: u32,
    /// Items on this page.
    pub returned_count: u32,
    /// Offset of the next page, when there is one.
    pub next_offset: Option<u32>,
    /// Whether another page exists.
    pub has_more: bool,
    /// Total items after filtering. Absent while `warming`.
    pub source_total_count: Option<u32>,
    /// True while the rest of a large discography is still being fetched
    /// in the background; ask again shortly for the full list.
    pub warming: bool,
    /// Where the list came from.
    pub source: CatalogSource,
    /// Sources that degraded while building the page.
    pub service_status: ServiceStatus,
}

/// One release group of an artist's discography that the library holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OwnedRelease {
    /// Release-group MBID.
    pub id: String,
    /// Title.
    pub title: Option<String>,
    /// Primary type (`Album`, `EP`, `Single`, `Other`, ...).
    pub primary_type: Option<String>,
    /// Secondary types (`Compilation`, `Live`, `Soundtrack`, ...).
    pub secondary_types: Vec<String>,
    /// First release year.
    pub year: Option<i32>,
    /// Where it stands in the caller's library.
    pub place: LibraryPlace,
    /// The copy the server holds, to link to and Add.
    pub local_album_id: String,
}

/// `GET /artists/{artist_mbid}/owned-releases`: every release group of the
/// artist's discography that the library holds, whatever its type. The
/// release-type preferences only shape the discography; the library part of
/// an artist page shows everything the library holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct OwnedReleases {
    /// The held release groups, newest first.
    pub items: Vec<OwnedRelease>,
    /// False while the rest of a large discography is still being fetched,
    /// or when MusicBrainz could not be asked: some held albums may be
    /// missing from `items`.
    pub complete: bool,
    /// Sources that degraded while building the list.
    pub service_status: ServiceStatus,
}

/// One album as a row in a list: discover shelves, charts and the
/// catalog's discovery rows share it. Absent means unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumRef {
    /// Album title.
    pub title: String,
    /// MusicBrainz release-group id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musicbrainz_id: Option<String>,
    /// Native library id, when the album is owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_id: Option<String>,
    /// Credited artist, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_name: Option<String>,
    /// The artist's MusicBrainz id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Cover URL, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Release date (`YYYY-MM-DD` or coarser), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// First release year, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// The release group's primary type, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_type: Option<ReleaseType>,
    /// Listen or play count behind the row, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_count: Option<i64>,
    /// True when the library holds this album.
    pub in_library: bool,
    /// Where it stands in the caller's library.
    #[serde(default)]
    pub place: LibraryPlace,
    /// True when an acquisition request is open for it.
    pub requested: bool,
}

/// A release group's MusicBrainz primary type, as a row shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseType {
    /// An album.
    Album,
    /// An EP.
    Ep,
    /// A single.
    Single,
    /// Any other type (`Broadcast`, `Other`).
    Other,
}

impl ReleaseType {
    /// The kind of a MusicBrainz primary type as sent, `None` when none
    /// was sent.
    pub fn from_primary_type(primary_type: Option<&str>) -> Option<Self> {
        let primary_type = primary_type?.trim();
        if primary_type.is_empty() {
            return None;
        }
        Some(if primary_type.eq_ignore_ascii_case("album") {
            Self::Album
        } else if primary_type.eq_ignore_ascii_case("ep") {
            Self::Ep
        } else if primary_type.eq_ignore_ascii_case("single") {
            Self::Single
        } else {
            Self::Other
        })
    }
}

impl AlbumRef {
    /// A row with only a title; the caller fills in the rest.
    pub fn titled(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            musicbrainz_id: None,
            local_id: None,
            artist_name: None,
            artist_id: None,
            cover_url: None,
            release_date: None,
            year: None,
            release_type: None,
            listen_count: None,
            in_library: false,
            place: LibraryPlace::NotHeld,
            requested: false,
        }
    }
}

/// One artist as a row in a list: discover shelves, charts and the
/// catalog's similar artists share it. Absent means unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistRef {
    /// Artist name.
    pub name: String,
    /// MusicBrainz artist id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musicbrainz_id: Option<String>,
    /// Native library id, when the artist is owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_id: Option<String>,
    /// Image URL, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    /// Listen or play count behind the row, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_count: Option<i64>,
    /// Number of owned albums in the library behind the row, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_count: Option<i64>,
    /// True when the library holds this artist.
    pub in_library: bool,
    /// Where the artist stands in the caller's library: theirs when it
    /// holds an album of theirs.
    #[serde(default)]
    pub place: LibraryPlace,
}

impl ArtistRef {
    /// A row with only a name; the caller fills in the rest.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            musicbrainz_id: None,
            local_id: None,
            image_url: None,
            listen_count: None,
            album_count: None,
            in_library: false,
            place: LibraryPlace::NotHeld,
        }
    }
}

/// `GET /artists/{artist_mbid}/similar`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SimilarArtistsResponse {
    /// Similar artists, most similar first.
    pub similar_artists: Vec<ArtistRef>,
    /// Provider that answered.
    pub source: ListenSource,
    /// False when the provider is not set up; the list is then empty.
    pub configured: bool,
    /// The source the caller asked for (or the preferred one). When it
    /// differs from `source`, the other service stood in.
    pub asked_source: ListenSource,
    /// Services that failed, or are switched off, while the list was built.
    pub unavailable_sources: Vec<ListenSource>,
    /// Services that give this list only to an account the person has not
    /// linked (ListenBrainz's popular songs and albums). Not a failure.
    pub needs_account: Vec<ListenSource>,
}

/// One of an artist's most played songs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TopSong {
    /// Song title.
    pub title: String,
    /// Credited artist.
    pub artist_name: String,
    /// Recording MBID, when known.
    pub recording_mbid: Option<String>,
    /// Release group the listens point at, when known.
    pub release_group_mbid: Option<String>,
    /// Release the listens point at, when known.
    pub original_release_mbid: Option<String>,
    /// That release's title, when known.
    pub release_name: Option<String>,
    /// Listen or play count, when the provider sent one.
    pub listen_count: Option<i64>,
    /// Disc of the song on that release, once its tracklist is known.
    pub disc_number: Option<u32>,
    /// Track number on that disc, once the tracklist is known.
    pub track_number: Option<u32>,
}

/// `GET /artists/{artist_mbid}/top-songs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TopSongsResponse {
    /// Songs, most played first.
    pub songs: Vec<TopSong>,
    /// Provider that answered.
    pub source: ListenSource,
    /// False when the provider is not set up.
    pub configured: bool,
    /// The source the caller asked for (or the preferred one). When it
    /// differs from `source`, the other service stood in.
    pub asked_source: ListenSource,
    /// Services that failed, or are switched off, while the list was built.
    pub unavailable_sources: Vec<ListenSource>,
    /// Services that give this list only to an account the person has not
    /// linked (ListenBrainz's popular songs and albums). Not a failure.
    pub needs_account: Vec<ListenSource>,
}

/// `GET /artists/{artist_mbid}/top-albums`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TopAlbumsResponse {
    /// Albums, most played first.
    pub albums: Vec<AlbumRef>,
    /// Provider that answered.
    pub source: ListenSource,
    /// False when the provider is not set up.
    pub configured: bool,
    /// The source the caller asked for (or the preferred one). When it
    /// differs from `source`, the other service stood in.
    pub asked_source: ListenSource,
    /// Services that failed, or are switched off, while the list was built.
    pub unavailable_sources: Vec<ListenSource>,
    /// Services that give this list only to an account the person has not
    /// linked (ListenBrainz's popular songs and albums). Not a failure.
    pub needs_account: Vec<ListenSource>,
}

/// `GET /albums/{album_id}/about`: keyless Wikipedia summary and merged
/// MusicBrainz/ListenBrainz tags.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumAboutResponse {
    /// Plain-text Wikipedia summary, when available.
    pub summary: Option<String>,
    /// Source Wikipedia page URL, present only when `summary` is set.
    pub source_url: Option<String>,
    /// Up to ten deduplicated genre and community tags.
    pub tags: Vec<String>,
}

/// What kind of purchase a link offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PurchaseKind {
    /// Download store.
    Digital,
    /// Mail order: CD, vinyl, cassette.
    Physical,
    /// Free download.
    Free,
}

/// One "where to buy" link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PurchaseLink {
    /// Store key (`bandcamp`, `qobuz`, `itunes`, `amazon`, ..., `other`).
    pub store: String,
    /// Display name, or the bare domain for unknown stores.
    pub label: String,
    /// Store page.
    pub url: String,
    /// Digital, physical or free.
    pub kind: PurchaseKind,
}

/// `GET /albums/{album_id}/purchase-options`. Bandcamp sorts first, then
/// specialist stores, then the large storefronts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PurchaseOptionsResponse {
    /// Download stores.
    pub digital: Vec<PurchaseLink>,
    /// Mail-order stores.
    pub physical: Vec<PurchaseLink>,
    /// Free downloads.
    pub free: Vec<PurchaseLink>,
    /// Bandcamp search for the album, always present as the fallback.
    pub bandcamp_search_url: String,
}

/// `GET /albums/{album_id}/plugin-details`: what metadata plugins add
/// about an album. Each field is the first plugin's answer (plugins asked
/// in name order); links and tags gather every plugin's, without repeats.
/// The page shows these below its own sources and only fills gaps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginDetails {
    /// Notes or biography.
    pub biography: Option<String>,
    /// External links (`http(s)` only).
    pub links: Vec<String>,
    /// Tags or genres.
    pub tags: Vec<String>,
    /// Image (`http(s)` only).
    pub image_url: Option<String>,
}

/// `GET /artists/{artist_mbid}/purchase-options`: the artist's own store
/// pages (Bandcamp, merch shop).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistPurchaseOptionsResponse {
    /// Store pages.
    pub links: Vec<PurchaseLink>,
    /// Bandcamp search for the artist, empty when the name is unknown.
    pub bandcamp_search_url: String,
}

/// `GET /albums/{album_id}/basic`: the album header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlbumBasicInfo {
    /// Album title.
    pub title: String,
    /// Canonical release-group MBID.
    pub musicbrainz_id: String,
    /// Credited artist.
    pub artist_name: String,
    /// Artist MBID, empty when the credit has none.
    pub artist_id: String,
    /// First release date.
    pub release_date: Option<String>,
    /// First release year.
    pub year: Option<i32>,
    /// Primary type (`Album`, `EP`, ...).
    #[serde(rename = "type")]
    pub album_type: Option<String>,
    /// Disambiguation comment.
    pub disambiguation: Option<String>,
    /// True when the library holds this album.
    pub in_library: bool,
    /// Where it stands in the caller's library.
    pub place: LibraryPlace,
    /// The copy the server holds, to link to and Add, when it holds one.
    pub local_album_id: Option<String>,
    /// True when an acquisition request is open for it.
    pub requested: bool,
    /// The album's cover, served by the covers route.
    pub cover_url: Option<String>,
    /// Album thumbnail already cached from TheAudioDB.
    pub album_thumb_url: Option<String>,
    /// Where the page came from.
    pub source: CatalogSource,
    /// Sources that degraded while building the page.
    pub service_status: ServiceStatus,
}

/// One track on an album page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumTrack {
    /// Position within its disc.
    pub position: u32,
    /// Track title.
    pub title: String,
    /// Disc number, starting at 1.
    pub disc_number: u32,
    /// Length in milliseconds.
    pub length: Option<u64>,
    /// Recording MBID.
    pub recording_id: Option<String>,
    /// Release-track MBID.
    pub release_track_id: Option<String>,
    /// Medium format (`CD`, `Digital Media`, `DVD`, ...).
    pub media_format: Option<String>,
}

/// How many tracks, given each one's medium format, are audio: a track
/// on a video medium (DVD, Blu-ray and the like, [`is_video_format`]) is
/// never downloaded, so an edition's count leaves it out.
#[must_use]
pub fn audio_track_count<'a>(formats: impl IntoIterator<Item = Option<&'a str>>) -> u32 {
    let audio = formats
        .into_iter()
        .filter(|format| !format.is_some_and(is_video_format))
        .count();
    u32::try_from(audio).unwrap_or(u32::MAX)
}

/// A medium of an edition that carries video, not downloadable audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumVideoDisc {
    pub disc_number: u32,
    /// Its format as MusicBrainz names it, such as `DVD-Video`.
    pub format: String,
}

/// The media of `tracks` that carry video ([`is_video_format`]), in disc
/// order.
#[must_use]
pub fn video_discs(tracks: &[AlbumTrack]) -> Vec<AlbumVideoDisc> {
    let mut discs: Vec<AlbumVideoDisc> = Vec::new();
    for track in tracks {
        let Some(format) = track
            .media_format
            .as_deref()
            .filter(|format| is_video_format(format))
        else {
            continue;
        };
        if !discs
            .iter()
            .any(|disc| disc.disc_number == track.disc_number)
        {
            discs.push(AlbumVideoDisc {
                disc_number: track.disc_number,
                format: format.to_owned(),
            });
        }
    }
    discs.sort_by_key(|disc| disc.disc_number);
    discs
}

/// The medium formats of `tracks`, one per track, for [`audio_track_count`].
pub fn track_formats(tracks: &[AlbumTrack]) -> impl Iterator<Item = Option<&str>> {
    tracks.iter().map(|track| track.media_format.as_deref())
}

/// `GET /albums/{album_id}/tracks`: the tracklist of the edition the page
/// shows (pinned, owned, or MusicBrainz's best).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlbumTracksInfo {
    /// Tracks in disc and position order.
    pub tracks: Vec<AlbumTrack>,
    /// How many of the tracks are audio: a video disc's tracks are listed
    /// but not counted.
    pub total_tracks: u32,
    /// The media that carry video, whose tracks are listed but never
    /// counted or fetched.
    #[serde(default)]
    pub video_discs: Vec<AlbumVideoDisc>,
    /// Total length in milliseconds, when any track has one.
    pub total_length: Option<u64>,
    /// First label.
    pub label: Option<String>,
    /// All labels credited on the selected edition, with navigable identities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<super::labels::ReleaseLabel>,
    /// Barcode.
    pub barcode: Option<String>,
    /// Release country.
    pub country: Option<String>,
    /// The edition shown.
    pub selected_release_mbid: Option<String>,
    /// Why that edition: `chosen` (by a person), `owned` (the best fit for
    /// the library's files), `file_count` or `preferred` (the edition
    /// preferences, for an album the library does not hold).
    pub pick_basis: Option<String>,
}

/// TheAudioDB album images. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumImages {
    /// Front thumbnail.
    pub album_thumb_url: Option<String>,
    /// Back cover.
    pub album_back_url: Option<String>,
    /// CD art.
    pub album_cdart_url: Option<String>,
    /// Spine.
    pub album_spine_url: Option<String>,
    /// 3D case.
    pub album_3d_case_url: Option<String>,
    /// 3D flat.
    pub album_3d_flat_url: Option<String>,
    /// 3D face.
    pub album_3d_face_url: Option<String>,
    /// 3D thumbnail.
    pub album_3d_thumb_url: Option<String>,
}

/// `GET /albums/{album_id}`: header, tracklist and artwork in one call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlbumInfo {
    /// The header.
    #[serde(flatten)]
    pub basic: AlbumBasicInfo,
    /// The tracklist.
    #[serde(flatten)]
    pub tracks: AlbumTracksInfo,
    /// TheAudioDB artwork, fetched and cached by this call.
    pub images: AlbumImages,
}

/// One edition (MusicBrainz release) of an album.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumEditionItem {
    /// Release MBID.
    pub release_mbid: String,
    /// Tracks across all media.
    pub track_count: u32,
    /// Release title.
    pub title: Option<String>,
    /// Disambiguation (`deluxe edition`, `remaster`).
    pub disambiguation: Option<String>,
    /// Release date.
    pub date: Option<String>,
    /// Release country.
    pub country: Option<String>,
    /// Packaging.
    pub packaging: Option<String>,
    /// Status (`Official`, `Promotion`, ...).
    pub status: Option<String>,
    /// Media formats (`CD`, `Digital Media`, `12" Vinyl`), in disc order.
    #[serde(default)]
    pub media_formats: Vec<String>,
    /// Number of discs (media), when known.
    #[serde(default)]
    pub disc_count: u32,
    /// Barcode, when known.
    #[serde(default)]
    pub barcode: Option<String>,
    /// First label, when known.
    #[serde(default)]
    pub label: Option<String>,
    /// First catalog number, when known.
    #[serde(default)]
    pub catalog_number: Option<String>,
    /// True when the library's copy is this edition.
    pub is_owned: bool,
    /// True when a person chose this edition for the library's copy.
    pub is_pinned: bool,
}

/// `GET /albums/{album_id}/editions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumEditionsResponse {
    /// Every edition MusicBrainz lists.
    pub items: Vec<AlbumEditionItem>,
    /// The edition a person chose for the library's copy, if any.
    pub pinned_release_mbid: Option<String>,
    /// Owned edition, if identified.
    pub owned_release_mbid: Option<String>,
    /// The edition the album page shows.
    pub selected_release_mbid: Option<String>,
    /// Why that edition: `chosen` (by a person), `owned` (the best fit for
    /// the library's files), `file_count` or `preferred` (the edition
    /// preferences, for an album the library does not hold).
    pub selected_basis: Option<String>,
}

/// `GET /albums/{album_id}/similar`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SimilarAlbumsResponse {
    /// Albums by similar artists.
    pub albums: Vec<AlbumRef>,
    /// Provider that answered.
    pub source: ListenSource,
    /// False when ListenBrainz is not set up.
    pub configured: bool,
}

/// `GET /albums/{album_id}/more-by-artist`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MoreByArtistResponse {
    /// Other release groups by the artist, in MusicBrainz browse order.
    pub albums: Vec<AlbumRef>,
    /// The artist's name, empty when MusicBrainz had nothing.
    pub artist_name: String,
}

/// Query for `GET /artists/{artist_mbid}/releases`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReleasesQuery {
    /// Items to skip (default 0).
    pub offset: Option<u32>,
    /// Page size, 1 to 200 (default 50).
    pub limit: Option<u32>,
}

/// Query for the artist discovery sections.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DiscoveryQuery {
    /// How many to return, 1 to 50.
    pub count: Option<u32>,
    /// Provider to ask; default is ListenBrainz.
    pub source: Option<ListenSource>,
}

/// Query for `GET /artists/{artist_mbid}/purchase-options`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistPurchaseQuery {
    /// Artist name for the Bandcamp search fallback.
    #[serde(default)]
    pub name: String,
}

/// Query for the album discovery rows.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AlbumArtistQuery {
    /// The album's artist MBID.
    pub artist_id: String,
    /// How many to return, 1 to 30 (default 10).
    pub count: Option<u32>,
}

/// Query for `GET /albums/resolve-mbid`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ResolveMbidQuery {
    /// A MusicBrainz release/release-group URL or raw UUID.
    pub input: String,
}

/// Hint extracted from a pasted MusicBrainz URL or bare UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MbidHint {
    /// A release URL.
    Release,
    /// A release-group URL.
    ReleaseGroup,
    /// A bare UUID, release group tried first.
    Unknown,
}

/// Strict parser accepting only `musicbrainz.org/(release|release-group)/<uuid>`
/// (including `www.` and `beta.`, `http`/`https`) or a bare MusicBrainz UUID.
/// Never dials user-provided hosts.
#[must_use]
pub fn parse_mbid_input(raw: &str) -> Option<(MbidHint, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_valid_mbid(trimmed) {
        return Some((MbidHint::Unknown, trimmed.to_ascii_lowercase()));
    }
    let after_scheme = if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        &trimmed[8..]
    } else if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        &trimmed[7..]
    } else {
        return None;
    };
    let (authority, path_rest) = after_scheme.split_once('/')?;
    if !(authority.eq_ignore_ascii_case("musicbrainz.org")
        || authority.eq_ignore_ascii_case("www.musicbrainz.org")
        || authority.eq_ignore_ascii_case("beta.musicbrainz.org"))
    {
        return None;
    }
    let path = path_rest.split(['?', '#']).next().unwrap_or_default();
    let mut segments = path.split('/').filter(|part| !part.is_empty());
    let kind = segments.next()?;
    let id = segments.next()?;
    if !is_valid_mbid(id) {
        return None;
    }
    let hint = if kind.eq_ignore_ascii_case("release") {
        MbidHint::Release
    } else if kind.eq_ignore_ascii_case("release-group") {
        MbidHint::ReleaseGroup
    } else {
        return None;
    };
    Some((hint, id.to_ascii_lowercase()))
}

/// Resolved MusicBrainz release or release-group target for manual album
/// matching and instant Match picking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ResolvedAlbumTarget {
    /// Canonical release-group MBID, lowercased.
    pub release_group_mbid: String,
    /// Release MBID when a release URL or id was resolved.
    pub release_mbid: Option<String>,
    /// Canonical title.
    pub title: String,
    /// Credited artist, when known.
    pub artist: Option<String>,
    /// First release year, when known.
    pub year: Option<i32>,
    /// Primary type (`Album`, `EP`, ...).
    pub album_type: Option<String>,
    /// Disambiguation comment, when known.
    pub disambiguation: Option<String>,
    /// Distinct audio track counts across editions of this release group,
    /// sorted ascending; empty when editions were not read.
    pub track_counts: Vec<u32>,
    /// Exact audio track count when resolved from a specific release.
    pub matched_release_track_count: Option<u32>,
    /// Unique media formats reported across editions.
    pub formats: Vec<String>,
    /// True when the caller's library holds this album.
    pub in_library: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mbid_input_accepts_only_musicbrainz_release_or_group_or_bare_uuid() {
        let id = "11111111-2222-3333-4444-555555555555";
        assert_eq!(
            parse_mbid_input(id),
            Some((MbidHint::Unknown, id.to_owned()))
        );
        assert_eq!(
            parse_mbid_input(&format!("https://musicbrainz.org/release/{id}")),
            Some((MbidHint::Release, id.to_owned()))
        );
        assert_eq!(
            parse_mbid_input(&format!(
                "http://beta.musicbrainz.org/release-group/{id}/details?foo=1"
            )),
            Some((MbidHint::ReleaseGroup, id.to_owned()))
        );
        assert_eq!(
            parse_mbid_input(&format!("https://musicbrainz.org/artist/{id}")),
            None
        );
        assert_eq!(
            parse_mbid_input(&format!("https://evil.example/release/{id}")),
            None
        );
        assert_eq!(
            parse_mbid_input(&format!(
                "https://musicbrainz.org@evil.example/release/{id}"
            )),
            None
        );
        assert_eq!(
            parse_mbid_input("aéééé"),
            None,
            "multibyte input before the scheme boundary is refused without panicking"
        );
        assert_eq!(parse_mbid_input("not-an-mbid"), None);
    }
}
