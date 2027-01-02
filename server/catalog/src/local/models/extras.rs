//! Auxiliary wire shapes: library stats, genres, gaps, formats, suggestions,
//! decades, lyrics, membership, status, and track resolution.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::super::stores::TrackRecord;
use super::{LibraryPlace, TrackView};

/// Library totals. Track and size totals count streamable tracks only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct StatsView {
    /// Albums in the catalog.
    pub total_albums: u64,
    /// Artists in the catalog.
    pub total_artists: u64,
    /// Streamable tracks in the catalog.
    pub total_tracks: u64,
    /// Summed streamable-track size, bytes.
    pub total_size_bytes: i64,
    /// Streamable-track counts by format label.
    pub format_breakdown: HashMap<String, u64>,
    /// Streamable tracks in a lossless codec (including ALAC in `.m4a`).
    pub lossless_tracks: u64,
    /// Total plays recorded by the caller in listening history.
    pub your_plays: u64,
    /// Albums the caller favorited.
    pub favorite_albums: u64,
    /// Artists the caller favorited.
    pub favorite_artists: u64,
    /// Tracks the caller favorited.
    pub favorite_tracks: u64,
    /// Identification reviews waiting on a person ("Needs you").
    pub review_count: u64,
    /// Albums whose edition is a best guess.
    pub guess_count: u64,
    /// Albums nothing on MusicBrainz fits.
    pub not_found_count: u64,
    /// Albums someone marked "Looks wrong".
    pub looks_wrong_count: u64,
    /// Albums to check, each once: a best guess, marked "Looks wrong" or
    /// with an open review.
    pub check_count: u64,
    /// Albums with streamable tracks and no MusicBrainz identity.
    pub local_only_count: u64,
    /// When the last library scan finished successfully, unix seconds.
    pub last_scan_at: Option<f64>,
}

/// One genre with streamable-only counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GenreView {
    /// Genre display name, representative casing.
    pub name: String,
    /// Streamable tracks carrying this tag.
    pub track_count: u64,
    /// Albums holding at least one such track.
    pub album_count: u64,
}

/// Genre listing, most tracks first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GenresResponse {
    /// Genres by descending track count, name tiebreak.
    pub items: Vec<GenreView>,
}

/// Query for cached missing release groups of one library artist.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistGapQuery {
    /// Maximum missing albums to return, clamped to 1-12. Default 6.
    pub limit: Option<i64>,
}

/// One cached release group for an artist that the library does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistGapAlbum {
    /// MusicBrainz release-group id.
    pub release_group_mbid: String,
    /// Album title.
    pub title: String,
    /// Credited artist name.
    pub artist_name: String,
    /// Release-group primary type (e.g. `Album`, `EP`), when known.
    pub primary_type: Option<String>,
    /// First release date string, when known.
    pub first_release_date: Option<String>,
    /// Release year parsed from `first_release_date`, when known.
    pub year: Option<i64>,
    /// Cover URL pointing at the release-group cover route, `null` when the
    /// cover cache already knows no art exists for this release group.
    pub cover_url: Option<String>,
    /// True when the cover cache already knows the release-group cover route
    /// has no art to answer with.
    pub art_missing: bool,
    /// Whether an open acquisition request already covers this release group.
    pub requested: bool,
    /// Always `not_held`: these are the albums the server lacks.
    pub place: LibraryPlace,
}

/// Cached missing discography rows for one library artist, read strictly from
/// local SQLite without contacting MusicBrainz.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistGapResponse {
    /// Resolved local artist id.
    pub artist_id: String,
    /// Linked MusicBrainz artist id, when identified.
    pub artist_mbid: Option<String>,
    /// Whether the artist's discography has been cached locally; distinguishes
    /// "not cached yet" (`false`) from "user owns everything cached" (`true`
    /// with empty `missing`).
    pub listed: bool,
    /// Missing cached release groups; empty when unlinked, uncached, or complete.
    pub missing: Vec<ArtistGapAlbum>,
}

/// How many albums one primary format has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumFormatCount {
    /// Lowercased format, e.g. `flac`.
    pub format: String,
    /// Listed albums whose most common track format it is.
    pub album_count: u64,
}

/// Every primary format the album list has, for its format filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumFormatCounts {
    /// Formats by descending album count, name tiebreak.
    pub items: Vec<AlbumFormatCount>,
}

/// The name an album page asks unlinked copies for.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UnlinkedCopiesQuery {
    /// Album title, as the album page shows it.
    pub title: String,
    /// Album artist name, as the album page shows it.
    pub artist: String,
}

/// A library album with no MusicBrainz match that shares an album page's
/// title and album artist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnlinkedCopy {
    /// Local album id.
    pub id: String,
    /// Album title, as the files name it.
    pub title: String,
    /// Indexed tracks.
    pub track_count: u64,
    /// Most common track format, lowercase; null without indexed tracks.
    pub format: Option<String>,
}

/// The unlinked copies of one album name, oldest first, three at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnlinkedCopies {
    /// Matching copies; empty when the library has none.
    pub copies: Vec<UnlinkedCopy>,
}

/// One suggested track, tagged with why it was picked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SuggestionTrack {
    /// Local track id.
    pub track_id: String,
    /// Track title.
    pub title: String,
    /// Album title.
    pub album_title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Local track-artist id, when credited.
    pub artist_id: Option<String>,
    /// Owning local album id.
    pub album_id: String,
    /// Linked release group of the owning album, when identified.
    pub release_group_mbid: Option<String>,
    /// True when the owning album has a folder image or an embedded picture.
    pub cover_available: bool,
    /// The owning album's `art_missing`: true when the server knows its
    /// cover routes have no art. False means ask.
    pub art_missing: bool,
    /// Container or codec label.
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
    /// Release year, when known.
    pub year: Option<i64>,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
    /// Disc number, when known (> 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<i64>,
    /// Track number within the disc, when known (> 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<i64>,
    /// Which pool the track came from.
    pub reason: SuggestionReason,
}

/// Why a track was suggested: the pool it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionReason {
    /// Among the newest imports.
    Recent,
    /// Among the oldest imports.
    Rediscover,
    /// A random pick.
    Surprise,
    /// A random pick from the asked-for decade.
    SameEra,
    /// Acoustically close to the currently playing seed track.
    ByEar,
}

/// A library track with why it was suggested and whether its album's
/// cover routes have no art.
impl From<(TrackRecord, SuggestionReason, bool)> for SuggestionTrack {
    fn from((track, reason, art_missing): (TrackRecord, SuggestionReason, bool)) -> Self {
        Self {
            track_id: track.id,
            title: track.title,
            album_title: track.album_title,
            artist_name: track.artist_name,
            artist_id: track.artist_id,
            album_id: track.album_id,
            release_group_mbid: track.release_group_mbid,
            cover_available: track.cover_available,
            art_missing,
            format: track.format,
            bit_depth: track.bit_depth,
            bit_rate: track.bit_rate,
            sample_rate: track.sample_rate,
            channels: track.channels,
            year: track.year,
            duration_seconds: track.duration_seconds,
            disc_number: (track.disc_number > 0).then_some(track.disc_number),
            track_number: (track.track_number > 0).then_some(track.track_number),
            reason,
        }
    }
}

/// Suggestion listing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SuggestionsResponse {
    /// Reason-tagged tracks, pools interleaved.
    pub items: Vec<SuggestionTrack>,
}

/// Suggestion query.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SuggestionsQuery {
    /// Track cap, 1-40. Default 12.
    pub limit: Option<i64>,
    /// Era anchor for the `same_era` pool, e.g. 1990.
    pub decade: Option<i64>,
    /// Optional currently playing local track id for `by_ear` acoustic suggestions.
    pub seed_track_id: Option<String>,
}

/// One decade shelf. Fetch the shelf's albums through the album list with
/// the same `decade` value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DecadeShelf {
    /// Decade start year, e.g. 1990.
    pub decade: i64,
    /// Human label, e.g. `1990s`.
    pub label: String,
    /// Albums dated to this decade.
    pub album_count: u64,
    /// Local album id for the shelf's cover, when one is available.
    pub cover_album_id: Option<String>,
}

/// Decade listing, ascending.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DecadesResponse {
    /// Shelves, oldest decade first.
    pub items: Vec<DecadeShelf>,
}

/// Recent-albums query.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RecentQuery {
    /// Card cap, 1-50. Default 20.
    pub limit: Option<i64>,
}

/// What part a lyric agent sings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LyricAgentRole {
    /// Lead singer.
    Main,
    /// Another singer.
    Voice,
    /// Background vocals.
    Bg,
    /// A group singing together.
    Group,
}

/// One singer, group, or background-vocal part named by cue lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LyricAgentView {
    /// Agent id, unique within the lyrics track.
    pub id: String,
    /// What part this agent sings.
    pub role: LyricAgentRole,
    /// Singer name, when the source supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What kind of secondary lyric layer a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LyricLayerKind {
    /// A translation into another language.
    Translation,
    /// A pronunciation or romanization layer.
    Pronunciation,
}

/// One word, syllable, or intervening separator segment within a cue line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LyricWordView {
    /// Segment text, sliced safely on UTF-8 character boundaries.
    pub text: String,
    /// Segment start, seconds.
    pub start_seconds: f64,
    /// Segment end, seconds.
    pub end_seconds: f64,
}

/// One word-timed part of a lyric line, sung by one agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LyricCueLineView {
    /// Index into `LyricsView::agents`, when the track names agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<usize>,
    /// Text of this part.
    pub text: String,
    /// Word and separator segments in order; concatenating them yields `text`.
    pub words: Vec<LyricWordView>,
}

/// One lyric line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LyricLine {
    /// Line text.
    pub text: String,
    /// Line start, seconds, for synced lyrics.
    pub start_seconds: Option<f64>,
    /// Line end, seconds, when the source carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_seconds: Option<f64>,
    /// Word-timed parts of this line, main part first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cue_lines: Vec<LyricCueLineView>,
}

/// One translation or pronunciation layer aligned with the main lyrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LyricLayerView {
    /// Whether this layer is a translation or pronunciation guide.
    pub kind: LyricLayerKind,
    /// BCP-47 language tag when named by the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Layer lines in time order.
    pub lines: Vec<LyricLine>,
}

/// Stored lyrics for one track. Missing lyrics read as 404, never empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LyricsView {
    /// Full text, lines joined with newlines.
    pub text: String,
    /// True when lines carry timestamps.
    pub is_synced: bool,
    /// Lyric lines in order.
    pub lines: Vec<LyricLine>,
    /// Singers, groups, and background-vocal parts named by `cue_lines`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<LyricAgentView>,
    /// Optional translation and pronunciation layers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<LyricLayerView>,
}

/// Which of these MusicBrainz album ids the library holds or has an open
/// request for. Ids compare case-insensitively.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct LibraryMembershipRequest {
    /// Release-group (or release) ids, at most 500 after de-duplication.
    #[serde(default)]
    pub album_ids: Vec<String>,
}

/// Membership answer. Every list is lowercase and sorted by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LibraryMembershipResponse {
    /// Asked ids the library holds with at least one streamable track.
    pub owned_ids: Vec<String>,
    /// Where each of `owned_ids` stands in the caller's library, in the same
    /// order. An asked id not here is not held.
    pub places: Vec<AlbumPlace>,
    /// Asked ids with an open acquisition request.
    pub requested_ids: Vec<String>,
    /// For each asked release group the library owns, how many of its
    /// tracks the library holds and how many its edition has.
    pub held_tracks: Vec<HeldTracks>,
}

/// Where one asked album stands in the caller's library. Over several
/// copies, the nearest to theirs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumPlace {
    /// The asked id, lowercase.
    pub id: String,
    /// Where it stands.
    pub place: LibraryPlace,
    /// The copy the server holds at that place, to link to and Add; absent
    /// when it holds none.
    pub local_album_id: Option<String>,
}

/// How much of one release group the library holds, over every album that
/// owns it: their tracks add up, to the edition's count at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HeldTracks {
    /// Lowercase release-group id.
    pub id: String,
    /// Tracks the library holds.
    pub held: u64,
    /// Tracks the edition has; `None` when neither the matched release nor
    /// the files' tags tell. A guess the files' tags contradict counts by
    /// its tags.
    pub expected: Option<u64>,
}

/// One artist value as the file carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TagArtistCredit {
    /// Artist name.
    pub name: String,
    /// Name as credited, when it differs.
    pub credited_name: Option<String>,
    /// Sort name.
    pub sort_name: Option<String>,
    /// MusicBrainz artist id.
    pub musicbrainz_artist_id: Option<String>,
    /// Text joining this credit to the next.
    pub join_phrase: String,
}

impl From<droppedneedle_library::tags::AudioArtistCredit> for TagArtistCredit {
    fn from(credit: droppedneedle_library::tags::AudioArtistCredit) -> Self {
        Self {
            name: credit.name,
            credited_name: credit.credited_name,
            sort_name: credit.sort_name,
            musicbrainz_artist_id: credit.musicbrainz_artist_id,
            join_phrase: credit.join_phrase,
        }
    }
}

/// One held track on the album status view, judged against the upgrade
/// settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LibraryStatusTrack {
    /// The track.
    #[serde(flatten)]
    pub track: TrackView,
    /// Quality tier of the file: `lossless`, `mp3_320`, `mp3_256`,
    /// `mp3_192`, or `low`.
    pub current_tier: String,
    /// True when upgrades are on and the file sits below the cutoff tier.
    pub below_cutoff: bool,
}

/// What the library holds for one album, by local id or MusicBrainz id.
/// Unknown albums answer with `in_library` false, never 404.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LibraryAlbumStatus {
    /// True when the server holds at least one streamable track, whoever's
    /// library the album is in: `place` says whether it is in the caller's.
    pub in_library: bool,
    /// Where the album stands in the caller's library. Over several copies,
    /// the nearest to theirs.
    pub place: LibraryPlace,
    /// The local album the id names or that holds the tracks; null when no
    /// local album does.
    pub album_id: Option<String>,
    /// Held streamable tracks.
    pub track_count: u64,
    /// Held tracks by album, disc and track.
    pub tracks: Vec<LibraryStatusTrack>,
}

/// One track position to look up in the library.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ResolveTrackItem {
    /// MusicBrainz release group (or release, or local album id) the track
    /// belongs to.
    #[serde(default)]
    pub release_group_mbid: Option<String>,
    /// Disc number; absent reads as disc 1.
    #[serde(default)]
    pub disc_number: Option<i64>,
    /// Track number within the disc.
    #[serde(default)]
    pub track_number: Option<i64>,
}

/// Track positions to resolve to playable local files. At most the first
/// 200 items are answered.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct ResolveTracksRequest {
    /// Positions in the caller's order.
    #[serde(default)]
    pub items: Vec<ResolveTrackItem>,
}

/// One answered position. The `source` fields are set only when a local
/// file holds the position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResolvedTrack {
    /// Echo of the asked album id.
    pub release_group_mbid: Option<String>,
    /// Echo of the asked disc.
    pub disc_number: Option<i64>,
    /// Echo of the asked track number.
    pub track_number: Option<i64>,
    /// `local` when a library file holds the position.
    pub source: Option<String>,
    /// Local track id to stream.
    pub track_source_id: Option<String>,
    /// Stream path for the local track.
    pub stream_url: Option<String>,
    /// Container or codec label of the file.
    pub format: Option<String>,
    /// Duration of the file, seconds.
    pub duration: Option<f64>,
}

/// Resolved positions, in the asked order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResolveTracksResponse {
    /// One answer per asked position (first 200).
    pub items: Vec<ResolvedTrack>,
}
