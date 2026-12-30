//! Radio plan, playlist suggestions, audio preview, and YouTube lookup DTOs for `/api/v3`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{ChartSection, ListenSource, RadioSeedKind};

// ---------------------------------------------------------------------------
// Radio and playlist suggestions
// ---------------------------------------------------------------------------

/// One seed row for an item-seeded radio plan.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RadioSeedItem {
    /// Seed MusicBrainz artist id.
    pub artist_mbid: String,
    /// Seed artist name.
    #[serde(default)]
    pub artist_name: String,
    /// Seed MusicBrainz release id, when seeded by album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_mbid: Option<String>,
    /// Seed album name.
    #[serde(default)]
    pub album_name: String,
}

/// Which tracks a radio plan may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RadioMode {
    /// Owned tracks only.
    Library,
    /// Owned tracks plus provider picks.
    #[default]
    Hybrid,
}

/// Body planning track-level radio. The UI resolves playback per track
/// (library rows use the native stream endpoint, the rest use YouTube or
/// 30-second previews).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RadioPlanRequest {
    /// What the plan starts from.
    pub seed_type: RadioSeedKind,
    /// Seed id: an artist or release-group mbid, a genre name, a library
    /// track id or a playlist id; empty for item seeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_id: Option<String>,
    /// Seed rows for `items` plans.
    #[serde(default)]
    pub items: Vec<RadioSeedItem>,
    /// Which tracks the plan may use.
    #[serde(default)]
    pub mode: RadioMode,
    /// Wanted track count.
    #[serde(default = "default_radio_count")]
    pub count: i64,
    /// The station's tracks so far, in the order they play: those played,
    /// then those still to play. None of them, nor another copy of one,
    /// comes again; the next tracks follow on from the last library one,
    /// and no thirty in a row hold more than four by one artist.
    #[serde(default)]
    pub station_tracks: Vec<StationTrack>,
    /// Library tracks the person asked for more like on this station:
    /// each seeds the station with double weight.
    #[serde(default)]
    pub more_like: Vec<String>,
    /// Library tracks the person said "Not this" to on this station: they
    /// never come again and tracks that sound like them come later.
    #[serde(default)]
    pub not_this: Vec<String>,
    /// Order by sound alone, without pushing down tracks from outside the
    /// seed's genre.
    #[serde(default)]
    pub sound_only: bool,
}

/// One of a station's tracks so far.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StationTrack {
    /// The library track, for one the library holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_track_id: Option<String>,
    /// Its recording's MusicBrainz id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// Its artist's MusicBrainz id; empty when not known.
    #[serde(default)]
    pub artist_mbid: String,
    /// Its artist's name.
    pub artist_name: String,
    /// Its title.
    pub track_name: String,
}

fn default_radio_count() -> i64 {
    30
}

/// One planned radio track.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RadioPlanTrack {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// MusicBrainz artist id, when known.
    pub artist_mbid: String,
    /// MusicBrainz recording id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// MusicBrainz release group id of its album, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_mbid: Option<String>,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// True when owned (resolves to the native stream endpoint).
    pub in_library: bool,
    /// Native file id for owned rows, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_file_id: Option<String>,
    /// Local album id for owned rows, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_album_id: Option<String>,
    /// File container for owned rows, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_format: Option<String>,
    /// Bit depth for owned lossless/PCM rows, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<i64>,
    /// Duration in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    /// Why it is on the station, built from the path that put it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RadioReason>,
}

/// What put a track on a station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RadioReasonKind {
    /// It sounds like one of the station's seed tracks.
    SoundsLike,
    /// It sounds like a track the person asked for more like.
    MoreLike,
    /// It is by an artist similar to the station's artist.
    CloseToArtist,
    /// It is by the station's own artist, or by an artist on its playlist.
    Seed,
    /// It is by an artist tagged with the station's genre.
    Genre,
    /// It is from the shelf the station plays.
    Shelf,
}

/// Why a track is on a station: one line and the names it is built from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RadioReason {
    /// What put it there.
    pub kind: RadioReasonKind,
    /// The line, a short sentence.
    pub line: String,
    /// The seed the line names: a track's title, an artist, an album, a
    /// playlist or a genre.
    pub seed_name: String,
    /// The seed track, for a track found by sound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_track_id: Option<String>,
    /// How close it sounds to that seed track, for a track found by
    /// sound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closeness: Option<droppedneedle_library::sound::Closeness>,
}

/// A radio plan, or the next chunk of an endless station.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RadioPlanResponse {
    /// Plan title.
    pub title: String,
    /// Planned tracks in order.
    pub tracks: Vec<RadioPlanTrack>,
    /// The station holds only library tracks although tracks the library
    /// lacks were asked for: no admin set up a source that plays them.
    #[serde(default)]
    pub library_only: bool,
}

/// Body generating one radio shelf.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RadioRequest {
    /// What the shelf starts from (`artist`, `album` or `genre`).
    pub seed_type: RadioSeedKind,
    /// Seed id (mbid or genre name).
    pub seed_id: String,
    /// Wanted row count.
    #[serde(default = "default_radio_shelf_count")]
    pub count: i64,
    /// Provider preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ListenSource>,
}

fn default_radio_shelf_count() -> i64 {
    10
}

/// Taste profile behind playlist suggestions.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistProfile {
    /// Artist mbids the playlist leans on.
    #[serde(default)]
    pub artist_mbids: Vec<String>,
    /// Genres per artist MBID on the playlist, from the library.
    #[serde(default)]
    pub genre_distribution: HashMap<String, Vec<String>>,
    /// Playlist track count.
    #[serde(default)]
    pub track_count: i64,
}

/// Body requesting playlist suggestions.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistSuggestionsRequest {
    /// Playlist to extend.
    pub playlist_id: String,
    /// Wanted suggestion count.
    #[serde(default = "default_radio_shelf_count")]
    pub count: i64,
    /// Provider preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ListenSource>,
}

/// Suggested rows for a playlist.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistSuggestionsResponse {
    /// Suggestions shelf.
    pub suggestions: ChartSection,
    /// Playlist the suggestions extend.
    pub playlist_id: String,
    /// Taste profile behind the suggestions.
    pub profile: PlaylistProfile,
}

// ---------------------------------------------------------------------------
// Previews (30-second, keyless)
// ---------------------------------------------------------------------------

/// Which of an album's tracks an album preview answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumPreviewMode {
    /// The first tracks with a preview, in album order.
    #[default]
    First,
    /// Up to three clips that show the album: its opener, its best-known
    /// track and a deep cut, in that order.
    Audition,
}

/// What an audition clip is to its album.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewRole {
    /// The first track that has a preview.
    Opener,
    /// The second track with a preview (iTunes publishes no ranking).
    BestKnown,
    /// The track nearest two thirds of the way through the album.
    DeepCut,
}

/// The service a preview clip comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSource {
    /// iTunes.
    Itunes,
}

/// One previewed track.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PreviewTrackItem {
    /// Track title.
    pub title: String,
    /// Artist name.
    pub artist_name: String,
    /// Preview audio URL (short-lived, never long-cached).
    pub preview_url: String,
    /// Preview length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<i64>,
    /// Album position, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    /// The service the clip comes from.
    pub source: PreviewSource,
    /// What the clip is to its album, in the audition mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PreviewRole>,
}

/// A 30-second track preview. Empty (no URL) means no provider had one.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TrackPreviewResponse {
    /// Preview audio URL, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    /// Track title, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Preview length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<i64>,
    /// Provider that served the preview, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// Ordered 30-second samples of an album.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AlbumPreviewResponse {
    /// Sampled tracks: in album order, or in the audition's play order.
    #[serde(default)]
    pub tracks: Vec<PreviewTrackItem>,
    /// Provider that served the previews, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<PreviewSource>,
}

// ---------------------------------------------------------------------------
// YouTube video lookups
// ---------------------------------------------------------------------------

/// A resolved YouTube video. `error: "not_found"` means the search ran and
/// found nothing; absence of both video and error never happens.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct YouTubeSearchResponse {
    /// Resolved video id, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_id: Option<String>,
    /// Embed URL, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed_url: Option<String>,
    /// Failure reason (`not_found`), when the search found nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// True when the answer came from cache.
    #[serde(default)]
    pub cached: bool,
}

/// YouTube data-API quota state.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct YouTubeQuotaResponse {
    /// Quota units spent in the current window.
    pub used: i64,
    /// Quota units available per window.
    pub limit: i64,
    /// Unix seconds when the window resets.
    pub resets_at: i64,
}
