//! Unified search DTOs: the native `/api/v3/search` shapes.
//!
//! Everything is snake_case. Hits come from MusicBrainz joined with the
//! library (`id` set when the library holds a copy). A song the library
//! holds carries [`SearchTrackDetail`], one it lacks
//! [`SearchRemoteTrackDetail`].
//! `in_library` and `requested` are read fresh from the library and the
//! request list on every search.

use droppedneedle_kernel::runtime_config::sections::ListenSource;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::local::models::LibraryPlace;

/// Which bucket a result came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    /// An artist.
    Artist,
    /// An album (release group).
    Album,
    /// A song (recording).
    Track,
}

/// Per-bucket MusicBrainz health for one search call. The values match what
/// the web UI's notice and stale-time logic expects. Library hits show
/// whatever the status says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchRemoteStatus {
    /// Full results.
    Ok,
    /// Some provider results missing; what arrived is shown. A full
    /// search's songs answer this while MusicBrainz's are still on their
    /// way, and the same search asked again shortly has them.
    Partial,
    /// The provider timed out; local matches are still shown.
    Timeout,
    /// The provider failed; local matches are still shown.
    Error,
    /// The provider is unavailable; a cached copy (up to six hours old)
    /// is shown.
    Stale,
}

/// One search hit. Cover art is absent on purpose: the covers endpoints
/// serve art by id, so search never duplicates those URLs.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchResultItem {
    /// Result bucket.
    pub kind: SearchKind,
    /// Library id, when the library holds this artist, album or track.
    /// Absent for MusicBrainz hits the library lacks.
    pub id: Option<String>,
    /// Display title (artist name, album title, or track title).
    pub title: String,
    /// Owning artist name, when the row has one.
    pub artist: Option<String>,
    /// Release year, when known.
    pub year: Option<i32>,
    /// MusicBrainz id: the hit's own for MusicBrainz hits, the match row's
    /// for library rows. Absent means unidentified, never failure.
    pub musicbrainz_id: Option<String>,
    /// True when the library holds this artist, album or song.
    pub in_library: bool,
    /// Where it stands in the caller's library.
    pub place: LibraryPlace,
    /// The album the server holds for an album or song hit, to Add: the
    /// hit's own album, or for a MusicBrainz album hit the copy of its
    /// release group, where the caller's library narrows.
    pub local_album_id: Option<String>,
    /// True when an acquisition request is open for this album or song.
    pub requested: bool,
    /// Match score, 0-100. MusicBrainz hits carry MusicBrainz's relevance;
    /// library rows score 100 exact, 90 prefix, 70 substring, and songs
    /// matched only through their artist or album 60. A MusicBrainz hit
    /// the library holds carries the better of the two. Library rows that
    /// match exactly or as a prefix rank above every other row. Ranks
    /// hits, never filters them.
    pub score: i32,
    /// MusicBrainz disambiguation comment.
    pub disambiguation: Option<String>,
    /// Artist type, or an `Album + Live` style type label.
    pub type_info: Option<String>,
    /// True when the server knows there is no cover to show: a library
    /// album, or a song's album, with no art of its own and no release
    /// group to look one up by. False means ask the cover routes.
    pub art_missing: bool,
    /// Library details of a song hit; present exactly when `kind` is
    /// `track` and the library holds the song.
    pub track: Option<SearchTrackDetail>,
    /// What requesting a song needs; present exactly when `kind` is
    /// `track` and the library lacks the song.
    pub remote_track: Option<SearchRemoteTrackDetail>,
}

/// What requesting a MusicBrainz song and showing its cover need: the
/// release it is shown under (the one its request tries first), its group
/// and the credited artist.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchRemoteTrackDetail {
    /// The release's group; covers come from it.
    pub release_group_mbid: String,
    /// The release.
    pub release_mbid: String,
    /// The release's title.
    pub album_title: Option<String>,
    /// Recording length, whole seconds.
    pub duration_seconds: Option<i64>,
    /// First credited artist.
    pub artist_mbid: Option<String>,
}

/// What playing a library song and linking its album need.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchTrackDetail {
    /// Owning library album id.
    pub album_id: String,
    /// Album title as tagged on the track.
    pub album_title: String,
    /// Library id of the first credited track artist, when credited.
    pub artist_id: Option<String>,
    /// The album's release group, when identified; covers fall back to it.
    pub release_group_mbid: Option<String>,
    /// Disc number.
    pub disc_number: i64,
    /// Track number within the disc.
    pub track_number: i64,
    /// Duration, seconds, when probed.
    pub duration_seconds: Option<f64>,
    /// Container or codec label, e.g. `flac`.
    pub format: String,
    /// Bit depth for lossless files, when probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<i64>,
    /// Bit rate in kbps, when probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<i64>,
    /// Sample rate in Hz, when probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i64>,
    /// Audio channel count, when probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<i64>,
    /// True when the owning album has artwork.
    pub cover_available: bool,
}

/// Unified search response: one ranked list per bucket plus the standout
/// hit per bucket, when one earns it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchResponse {
    /// Matching artists, best first.
    pub artists: Vec<SearchResultItem>,
    /// Matching albums, best first.
    pub albums: Vec<SearchResultItem>,
    /// Matching tracks, best first.
    pub tracks: Vec<SearchResultItem>,
    /// Standout artist hit, if one scored high enough to headline.
    pub top_artist: Option<SearchResultItem>,
    /// Standout album hit, if one scored high enough to headline.
    pub top_album: Option<SearchResultItem>,
    /// Standout track hit, if one scored high enough to headline.
    pub top_track: Option<SearchResultItem>,
    /// Provider health for the artist bucket.
    pub artist_status: SearchRemoteStatus,
    /// Provider health for the album bucket.
    pub album_status: SearchRemoteStatus,
    /// Provider health for the track bucket; `partial` while MusicBrainz's
    /// songs are still on their way.
    pub track_status: SearchRemoteStatus,
    /// How a query that is a song link went; null for any other query.
    pub link: Option<SearchLinkStatus>,
}

/// How a song link searched for went. A link's songs are the track bucket;
/// the other buckets stay empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchLinkStatus {
    /// The link was read: its songs are the tracks, and `track_status`
    /// says how MusicBrainz answered.
    Read,
    /// The link was read, and MusicBrainz has no song that matches it.
    NoMatch,
    /// The link's service does not hold the song or did not answer.
    Unreadable,
    /// A Spotify link was given, and Spotify is not set up or is switched
    /// off.
    NeedsSpotify,
}

/// One bucket drill-down page.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SearchBucketResponse {
    /// Echoed bucket name.
    pub bucket: String,
    /// Echoed page size.
    pub limit: u32,
    /// Echoed offset.
    pub offset: u32,
    /// This page of hits, best first. Library rows page in step with
    /// MusicBrainz hits, so a page can hold up to `limit` of each.
    pub results: Vec<SearchResultItem>,
    /// Standout hit, present only on the first page and only when one
    /// scored high enough to headline.
    pub top_result: Option<SearchResultItem>,
    /// Provider health for this bucket.
    pub status: SearchRemoteStatus,
}

/// One typeahead suggestion.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SuggestResult {
    /// Suggestion bucket.
    pub kind: SearchKind,
    /// Display title.
    pub title: String,
    /// Owning artist name, when the row has one.
    pub artist: Option<String>,
    /// Release year, when known.
    pub year: Option<i32>,
    /// Library id, when the library holds it.
    pub id: Option<String>,
    /// MusicBrainz id, when known.
    pub musicbrainz_id: Option<String>,
    /// True when the library holds it.
    pub in_library: bool,
    /// Where it stands in the caller's library.
    pub place: LibraryPlace,
    /// The album the server holds for an album or song hit, to Add.
    pub local_album_id: Option<String>,
    /// True when an acquisition request is open for this album.
    pub requested: bool,
    /// MusicBrainz disambiguation comment.
    pub disambiguation: Option<String>,
    /// Match score, 0-100, same scale as full search.
    pub score: i32,
}

/// Typeahead response: one merged list across buckets, best first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SuggestResponse {
    /// Suggestions, best first.
    pub results: Vec<SuggestResult>,
    /// Provider health for the suggestion call.
    pub status: SearchRemoteStatus,
}

/// Query params for `GET /api/v3/search`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchQuery {
    /// Search text. Required; blank is a 400.
    pub q: String,
    /// Max artists (0-100, default 10).
    pub limit_artists: Option<u32>,
    /// Max albums (0-100, default 10).
    pub limit_albums: Option<u32>,
    /// Max tracks (0-100, default 10).
    pub limit_tracks: Option<u32>,
    /// Comma-separated subset (`artists,albums,tracks`); absent means all.
    pub buckets: Option<String>,
    /// Where to look; absent means `all`.
    #[param(inline)]
    pub scope: Option<SearchScope>,
}

/// Where a unified search looks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchScope {
    /// The library and MusicBrainz.
    #[default]
    All,
    /// The library alone: MusicBrainz is not asked.
    Library,
}

/// Query params for `GET /api/v3/search/{bucket}`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BucketQuery {
    /// Search text. Required; blank is a 400.
    pub q: String,
    /// Page size (1-100, default 50).
    pub limit: Option<u32>,
    /// Pagination offset (default 0).
    pub offset: Option<u32>,
}

/// Query params for `GET /api/v3/search/suggest`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SuggestQuery {
    /// Search text. Queries shorter than two characters return an empty
    /// 200, so the typeahead never errors mid-typing.
    pub q: String,
    /// Max suggestions (1-10, default 5).
    pub limit: Option<u32>,
}

/// One artist row to enrich.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ArtistEnrichmentRequest {
    /// Provider artist id.
    pub musicbrainz_id: String,
    /// Artist name, a fallback key for providers without the id.
    #[serde(default)]
    pub name: String,
}

/// One album row to enrich.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AlbumEnrichmentRequest {
    /// Provider release-group id.
    pub musicbrainz_id: String,
    /// Album artist name, a fallback key for providers without the id.
    #[serde(default)]
    pub artist_name: String,
    /// Album name, a fallback key for providers without the id.
    #[serde(default)]
    pub album_name: String,
}

/// The single enrich-batch body: both enrichable buckets in one call.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct EnrichmentBatchRequest {
    /// Artists to enrich (capped per bucket, extras ignored).
    #[serde(default)]
    pub artists: Vec<ArtistEnrichmentRequest>,
    /// Albums to enrich (capped per bucket, extras ignored).
    #[serde(default)]
    pub albums: Vec<AlbumEnrichmentRequest>,
}

/// Enriched artist counts. Absent counts mean unknown, never zero.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ArtistEnrichment {
    /// Echoed provider artist id.
    pub musicbrainz_id: String,
    /// Known release-group count, when the provider reported one.
    pub release_group_count: Option<i64>,
    /// Listen count, when the provider reported one.
    pub listen_count: Option<i64>,
}

/// Enriched album counts. Absent counts mean unknown, never zero.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AlbumEnrichment {
    /// Echoed provider release-group id.
    pub musicbrainz_id: String,
    /// Known track count, when the provider reported one.
    pub track_count: Option<i64>,
    /// Listen count, when the provider reported one.
    pub listen_count: Option<i64>,
}

/// One degraded source inside an otherwise successful batch. The recording
/// is the error signal: optional enrichment degrades, never fails.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Degradation {
    /// Source that degraded (`listenbrainz`).
    pub source: String,
    /// Fixed machine code; provider detail never reaches the wire.
    pub code: String,
    /// Fixed human message.
    pub message: String,
}

/// Enrich-batch response for both buckets plus degradation notes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EnrichmentResponse {
    /// Artist counts, same order as the request.
    pub artists: Vec<ArtistEnrichment>,
    /// Album counts, same order as the request.
    pub albums: Vec<AlbumEnrichment>,
    /// Provider that answered; `null` when none did, and the counts are
    /// then absent, never zero-filled.
    pub source: Option<ListenSource>,
    /// Sources that degraded while answering; usually empty.
    pub degradations: Vec<Degradation>,
}
