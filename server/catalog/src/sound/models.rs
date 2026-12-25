//! Request, query, and response DTOs for `/api/v3/sound/*` and
//! `/api/v3/library/albums/{id}/similar-by-ear`.

use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::{Closeness, CuratedSoundTag, SoundViewScope};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::discover::clock::ClockStatus;
use crate::discover::models::{TimeMixTrackKind, TimeSlot};

// ---------------------------------------------------------------------------
// Shared query / track shapes
// ---------------------------------------------------------------------------

/// Library scope query parameter (`?view=mine|server`).
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SoundViewQuery {
    /// `mine` (default: caller's own library) or `server` (whole server).
    pub view: Option<SoundViewScope>,
}

/// Hydrated playable library track returned across Sound Hub & Queue DJ routes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SoundTrackItem {
    /// Local track id.
    pub track_id: String,
    /// Owning local album id.
    pub album_id: String,
    /// Primary local track-artist id, when credited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Track title.
    pub title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_title: Option<String>,
    /// Track length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Track number within the disc (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// Disc number (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<i64>,
    /// True when the server knows cover routes for this album answer 404.
    pub art_missing: bool,
    /// Where the owning album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play this track.
    pub playable: bool,
}

// ---------------------------------------------------------------------------
// Status (`GET /api/v3/sound/status`)
// ---------------------------------------------------------------------------

/// High-level readiness state shown in the Sound hub (free of admin paths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoundStatusState {
    /// Sound analysis is switched off.
    Off,
    /// Sound analysis is enabled with tracks still remaining to analyse.
    Indexing,
    /// Sound analysis is enabled and caught up on indexed tracks.
    Ready,
}

/// Public sound-engine status for signed-in users (no admin paths, error traces,
/// or per-user private counts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundStatusResponse {
    /// Whether sound analysis is switched on.
    pub enabled: bool,
    /// Readiness state (`off`, `indexing`, or `ready`).
    pub state: SoundStatusState,
    /// Number of tracks currently analysed at the serving version.
    pub analysed_count: u64,
    /// Total indexed tracks on the server.
    pub total_tracks: u64,
    /// Tracks still remaining to analyse.
    pub remaining_count: u64,
    /// Albums currently mapped on the 2D Sound Map.
    pub albums_mapped: u64,
    /// Human-readable model label (`MSD MusiCNN`).
    pub model_label: String,
    /// True while enabled, unpaused, and tracks remain to analyse.
    pub is_indexing: bool,
    /// True when an admin paused background analysis.
    pub paused: bool,
}

// ---------------------------------------------------------------------------
// 2D Sound Map (`GET /sound/map`, `POST /sound/map/inspect`, `POST /sound/map/tracks`)
// ---------------------------------------------------------------------------

/// One organic spatial region label on the 2D Sound Map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundMapRegion {
    /// Human-readable region label.
    pub label: String,
    /// Canonical snake_case slug for styling/filtering.
    pub slug: String,
    /// Normalized X coordinate (`0..=65535`).
    pub x: u16,
    /// Normalized Y coordinate (`0..=65535`).
    pub y: u16,
    /// Number of visible albums in this region's cell.
    pub album_count: u32,
}

/// Compact in-memory 2D Sound Map projection (`~160 KB` gzipped @ 10k albums).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundMapResponse {
    /// Local album ids in parallel with `xs`, `ys`, `primary_tags`, `curated_masks`,
    /// `artist_groups`, and `track_counts`.
    pub album_ids: Vec<String>,
    /// Normalized X coordinates (`0..=65535`).
    pub xs: Vec<u16>,
    /// Normalized Y coordinates (`0..=65535`).
    pub ys: Vec<u16>,
    /// Palette index into `tag_labels` (`0..tag_labels.len()`, or `255` = none).
    pub primary_tags: Vec<u8>,
    /// 14-bit `CuratedSoundTag` bitmask per album for instant Tag Spotlight.
    pub curated_masks: Vec<u16>,
    /// Dense per-caller artist group id for instant Artist Footprint Spotlight.
    pub artist_groups: Vec<u32>,
    /// Analysed track count per album.
    pub track_counts: Vec<u16>,
    /// Palette labels matching `primary_tags` indices (`0..26`).
    pub tag_labels: Vec<String>,
    /// Organic collision-culled spatial region labels for caller-visible albums.
    pub regions: Vec<SoundMapRegion>,
}

/// Request body for `POST /api/v3/sound/map/inspect` (`1..=20` album ids).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SoundMapInspectRequest {
    /// Local album ids to inspect (`1..=20`).
    pub album_ids: Vec<String>,
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
}

/// Detailed hover/inspection metadata for one album on the 2D Sound Map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundMapAlbumDetail {
    /// Local album id.
    pub album_id: String,
    /// Album title.
    pub title: String,
    /// Album artist display name.
    pub artist_name: String,
    /// Local album-artist id.
    pub artist_id: String,
    /// Release year, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    /// Total indexed tracks on this album.
    pub track_count: u32,
    /// Analysed tracks contributing to this album's centroid.
    pub analysed_count: u32,
    /// Top curated sound tags for this album.
    pub top_tags: Vec<CuratedSoundTag>,
    /// True when the server knows cover routes for this album answer 404.
    pub art_missing: bool,
    /// Where this album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play tracks on this album.
    pub playable: bool,
    /// First analysed track on this album for 1-click Play / Pin A / Pin B.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_track_id: Option<String>,
}

/// Response for `POST /api/v3/sound/map/inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundMapInspectResponse {
    /// Visible album details, in request order.
    pub albums: Vec<SoundMapAlbumDetail>,
}

/// Request body for `POST /api/v3/sound/map/tracks` (`1..=500` album ids).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SoundMapTracksRequest {
    /// Local album ids from a lasso or map selection (`1..=500`).
    pub album_ids: Vec<String>,
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
    /// Track cap (`1..=100`, default 40).
    pub limit: Option<usize>,
    /// Shuffle track selection across the selected albums (default false).
    pub shuffle: Option<bool>,
}

/// Response for `POST /api/v3/sound/map/tracks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SoundMapTracksResponse {
    /// Playable tracks spread across the selected albums, skip-filtered.
    pub tracks: Vec<SoundTrackItem>,
}

// ---------------------------------------------------------------------------
// Sonic Journeys (`POST /api/v3/sound/journey`)
// ---------------------------------------------------------------------------

/// Request body for `POST /api/v3/sound/journey`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JourneyRequest {
    /// Starting local track id.
    pub from_track_id: String,
    /// Destination local track id.
    pub to_track_id: String,
    /// Total steps including start and end (`3..=30`, default 7).
    pub steps: Option<usize>,
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
}

/// One step along an A-to-B sonic journey.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JourneyStepItem {
    /// Local track id.
    pub track_id: String,
    /// Owning local album id.
    pub album_id: String,
    /// Primary local track-artist id, when credited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Track title.
    pub title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_title: Option<String>,
    /// Track length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Track number within the disc (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// Disc number (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<i64>,
    /// True when the server knows cover routes for this album answer 404.
    pub art_missing: bool,
    /// Where the owning album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play this track.
    pub playable: bool,
    /// Cosine distance from the previous step (`None` on step 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hop_distance: Option<f32>,
    /// Transition smoothness percentage (`5..=100`, `None` on step 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smoothness_pct: Option<u8>,
}

/// Complete A-to-B sonic journey response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JourneyResponse {
    /// Ordered steps from `from_track_id` to `to_track_id`.
    pub steps: Vec<JourneyStepItem>,
    /// Requested step count.
    pub requested_steps: usize,
    /// Mean transition smoothness across all hops, when `steps.len() >= 2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_smoothness_pct: Option<u8>,
    /// Index (`1..steps.len()`) of the largest acoustic jump, when `steps.len() >= 2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weakest_hop_index: Option<usize>,
    /// Largest cosine hop distance along the path, when `steps.len() >= 2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hop_distance: Option<f32>,
}

// ---------------------------------------------------------------------------
// Curated Sound Tags (`GET /sound/tags`, `GET /sound/tags/tracks`)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v3/sound/tags`.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SoundTagsQuery {
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
    /// 0 to 3 unique comma-separated curated tag slugs for live co-occurrence counts.
    pub selected: Option<String>,
}

/// One curated sound tag with its live co-occurrence count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundTagSummary {
    /// Curated sound tag enum value.
    pub tag: CuratedSoundTag,
    /// Wire/DB slug.
    pub slug: String,
    /// Human-readable label.
    pub label: String,
    /// Tracks matching `selected` union this tag under caller's scope.
    pub count: u32,
}

/// Response for `GET /api/v3/sound/tags`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundTagsResponse {
    /// Total analysed tracks visible in the caller's scope.
    pub total_analysed_tracks: u32,
    /// Currently selected tags (`0..=3`).
    pub selected: Vec<CuratedSoundTag>,
    /// Tracks matching every tag in `selected`.
    pub matching_tracks: u32,
    /// All 14 curated tags with live co-occurrence counts.
    pub tags: Vec<SoundTagSummary>,
}

/// Query parameters for `GET /api/v3/sound/tags/tracks`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SoundTagTracksQuery {
    /// 1 to 3 unique comma-separated curated tag slugs.
    pub tags: String,
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
    /// Track cap (`1..=100`, default 50).
    pub limit: Option<usize>,
}

/// One track matching a curated multi-tag sound query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SoundTaggedTrackItem {
    /// Local track id.
    pub track_id: String,
    /// Owning local album id.
    pub album_id: String,
    /// Primary local track-artist id, when credited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Track title.
    pub title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_title: Option<String>,
    /// Track length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Track number within the disc (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// Disc number (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<i64>,
    /// True when the server knows cover routes for this album answer 404.
    pub art_missing: bool,
    /// Where the owning album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play this track.
    pub playable: bool,
    /// Tag match strength (`1..=100`).
    pub score_pct: u8,
}

/// Response for `GET /api/v3/sound/tags/tracks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SoundTagTracksResponse {
    /// Queried curated sound tags (`1..=3`).
    pub tags: Vec<CuratedSoundTag>,
    /// Matching tracks ranked by calibrated lift geometric mean, artist-spread and skip-filtered.
    pub tracks: Vec<SoundTaggedTrackItem>,
}

// ---------------------------------------------------------------------------
// Similar Albums by Ear (`GET /api/v3/library/albums/{id}/similar-by-ear`)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v3/library/albums/{id}/similar-by-ear`.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SimilarAlbumsByEarQuery {
    /// Maximum albums returned (`1..=30`, default 8).
    pub limit: Option<usize>,
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
}

/// One album sounding acoustically close to the asked album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SimilarAlbumByEarItem {
    /// Local album id.
    pub album_id: String,
    /// Album title.
    pub title: String,
    /// Album artist display name.
    pub artist_name: String,
    /// Local album-artist id.
    pub artist_id: String,
    /// Release year, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    /// Linked release-group MBID, when matched (`None` for local-only albums).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    /// Indexed track count on this album.
    pub track_count: u32,
    /// Acoustic closeness word.
    pub closeness: Closeness,
    /// Calibrated similarity percentage (`5..=100`).
    pub match_pct: u8,
    /// Top curated sound tags for this album.
    pub top_tags: Vec<CuratedSoundTag>,
    /// True when the server knows cover routes for this album answer 404.
    pub art_missing: bool,
    /// Where this album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play tracks on this album.
    pub playable: bool,
}

/// Response for `GET /api/v3/library/albums/{id}/similar-by-ear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SimilarAlbumsByEarResponse {
    /// Resolved current local album id.
    pub album_id: String,
    /// Nearest albums by ear (works for both matched and local-only albums).
    pub albums: Vec<SimilarAlbumByEarItem>,
}

// ---------------------------------------------------------------------------
// Listening Clock (`GET /api/v3/sound/clock`)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v3/sound/clock`.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SoundClockQuery {
    /// Optional IANA timezone override (e.g. `America/New_York`).
    pub tz: Option<String>,
}

/// One hydrated track inside a Time-of-Day mix on `GET /api/v3/sound/clock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClockMixTrackView {
    /// Whether this track came from slot play history or sound proximity.
    pub kind: TimeMixTrackKind,
    /// Local track id.
    pub track_id: String,
    /// Owning local album id.
    pub album_id: String,
    /// Primary local track-artist id, when credited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Track title.
    pub title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_title: Option<String>,
    /// Track length in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Track number within the disc (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// Disc number (> 0), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<i64>,
    /// True when the server knows cover routes for this album answer 404.
    pub art_missing: bool,
    /// Where the owning album stands in the caller's library.
    pub place: LibraryPlace,
    /// Whether the caller may directly play this track.
    pub playable: bool,
}

/// One hydrated Time-of-Day mix returned by `GET /api/v3/sound/clock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClockTimeMixView {
    /// Deterministic mix id (`<user_id>:time:<slot>`).
    pub id: String,
    /// Circadian window.
    pub slot: TimeSlot,
    /// Display name.
    pub name: String,
    /// Local calendar day (`YYYY-MM-DD`).
    pub day: String,
    /// Top descriptive sound tags for this window.
    pub top_tags: Vec<String>,
    /// Hydrated playable tracks in energy-arc order.
    pub tracks: Vec<ClockMixTrackView>,
}

/// Metadata summary for one circadian slot on `GET /api/v3/sound/clock`
/// (hydrated tracks live solely in top-level `mixes` to avoid duplicating payloads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundClockSlotView {
    /// Circadian time window.
    pub slot: TimeSlot,
    /// Analysed plays falling in this discrete slot over the last 365 days.
    pub play_count: u32,
    /// Distinct analysed tracks played in this discrete slot.
    pub distinct_tracks: u32,
    /// Whether this slot cleared the play/distinctiveness gate and has a mix.
    pub active: bool,
    /// Top descriptive sound tags for this window.
    pub top_tags: Vec<String>,
}

/// Strictly private (`S2-5`) Listening Clock response for `GET /api/v3/sound/clock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SoundClockResponse {
    /// Honest 3-state circadian readiness status.
    pub status: ClockStatus,
    /// Effective IANA timezone name used to bucket plays.
    pub timezone: String,
    /// Caller's current circadian time slot.
    pub current_slot: TimeSlot,
    /// Caller's 24-hour play counts (index `0..24` in local time).
    pub hourly_plays: Vec<u32>,
    /// Metadata summary for each of the four circadian slots.
    pub slots: Vec<SoundClockSlotView>,
    /// Hydrated Time-of-Day mixes passing the play and distinctiveness gate.
    pub mixes: Vec<ClockTimeMixView>,
    /// Number of library tracks currently rested by caller's private skip learning.
    pub rested_track_count: u32,
}

// ---------------------------------------------------------------------------
// Queue DJs (`POST /api/v3/sound/dj/picks`)
// ---------------------------------------------------------------------------

/// Tape personality steering automatic queue picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueDjMode {
    /// Insert 0..=3 stepping stones between the current track and upcoming album boundary.
    Bridge,
    /// Stay anchored to the sonic pocket of an anchor track.
    Freeze,
    /// Surface acoustically matching unplayed or long-untouched deep cuts.
    DeepCut,
    /// Follow MusicBrainz band/member links (falling back to artist neighbours) inside the library.
    Lineage,
    /// Introduce unowned Discover picks (YouTube / 30s preview) or playable server tracks outside the caller's library.
    Scout,
}

/// Playback tier of one Queue DJ pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DjPickKind {
    /// Track from the caller's own library.
    Local,
    /// Full track available on the server outside the caller's own library (respecting `MAY_PLAY`).
    ServerTrack,
    /// Unowned Discover pick playable via YouTube.
    DiscoverYoutube,
    /// Unowned Discover pick playable via lazy 30-second preview (zero upstream calls during pick selection).
    DiscoverPreview,
}

/// Metadata for an unowned Discover pick (`DiscoverYoutube` / `DiscoverPreview`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DjDiscoverTrack {
    /// Track or release title.
    pub title: String,
    /// Artist display name.
    pub artist_name: String,
    /// MusicBrainz artist id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_title: Option<String>,
    /// MusicBrainz release-group id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    /// Track duration in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// Cover URL (internal `/api/v3/covers/...` route), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
}

/// One Queue DJ pick with its evidence-backed trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DjPick {
    /// Playback tier (`local`, `server_track`, `discover_youtube`, or `discover_preview`).
    pub kind: DjPickKind,
    /// Short evidence-backed trace (`<= 48` chars).
    pub trace: String,
    /// Hydrated library track for `local` / `server_track` picks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<SoundTrackItem>,
    /// Discover track metadata for `discover_youtube` / `discover_preview` picks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discover: Option<DjDiscoverTrack>,
}

/// Request body for `POST /api/v3/sound/dj/picks`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct DjPicksRequest {
    /// Active Queue DJ personality.
    pub mode: QueueDjMode,
    /// Local track id currently playing (or tail before the album boundary).
    pub current_track_id: String,
    /// Optional locked anchor track id for `freeze`.
    pub anchor_track_id: Option<String>,
    /// Optional upcoming track id across the album boundary for `bridge`.
    pub next_track_id: Option<String>,
    /// Track or release-group ids already played/queued to exclude (`<= 200`).
    #[serde(default)]
    pub exclude_track_ids: Vec<String>,
    /// Optional minimum star rating (`1..=5`): tracks rated strictly below this are excluded.
    pub min_rating: Option<u8>,
    /// Whether `scout` may return 30-second preview picks when YouTube is off (default `true`).
    pub include_previews: Option<bool>,
    /// Maximum picks to return (`1..=4`, default `2`; `bridge` chooses 0..=3 adaptively unless capped).
    pub limit: Option<usize>,
    /// Library scope (`mine` default, or `server`).
    pub view: Option<SoundViewScope>,
}

/// Response for `POST /api/v3/sound/dj/picks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DjPicksResponse {
    /// Echoed DJ mode.
    pub mode: QueueDjMode,
    /// Selected picks in queue insertion order.
    pub picks: Vec<DjPick>,
    /// Honest human-readable note when 0 picks were needed or available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
}
