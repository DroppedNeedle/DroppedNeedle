//! Wire shapes for the library reads. All snake_case, all generated into
//! the OpenAPI doc; the frontend consumes the generated client, never copies.
//!
//! Counts are streamable-only throughout: tracks whose file is missing or
//! excluded never inflate album, artist, genre, or library totals. Favorite
//! flags and counts reflect the caller only.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::stores::{AlbumRecord, ArtistRecord, TrackRecord};

/// `linked` when an identity row exists, else `local_only`.
fn identity_state(linked: bool) -> String {
    if linked { "linked" } else { "local_only" }.to_owned()
}

/// One catalog album.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlbumView {
    /// Local album id.
    pub id: String,
    /// Album title.
    pub title: String,
    /// Album artist display name.
    pub artist_name: String,
    /// Local album-artist id.
    pub artist_id: String,
    /// Linked MusicBrainz release group, when identified.
    pub release_group_mbid: Option<String>,
    /// Linked MusicBrainz release, when an exact release is known.
    pub release_mbid: Option<String>,
    /// Linked MusicBrainz artist id, when the artist is identified.
    pub artist_mbid: Option<String>,
    /// `local_only` or `linked`.
    pub identity_state: String,
    /// True when the match is a guess its files' tags contradict
    /// (`NAMED_GROUP_DIFFERS`). It owns no group through that guess, so the
    /// album opens as its own page, not as `release_group_mbid`'s.
    pub guess_contradicted: bool,
    /// Streamable tracks on this album.
    pub track_count: u64,
    /// Tracks the album's edition has: the matched MusicBrainz release's
    /// tracklist while the catalog holds it, else the totals its files'
    /// tags give; a guess the files' tags contradict counts by its tags.
    /// `None` when neither tells.
    pub expected_track_count: Option<u64>,
    /// How many tracks of its edition the copy is missing, as its album
    /// page's plan counts them; only on the missing-tracks list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unowned_count: Option<usize>,
    /// Summed streamable-track duration, seconds.
    pub total_duration_seconds: f64,
    /// Summed streamable-track size, bytes.
    pub total_size_bytes: i64,
    /// Most common track format, when any track exists.
    pub format: Option<String>,
    /// Rounded average bitrate, kbps, of indexed tracks in the album's primary
    /// format, when any track has a positive bitrate.
    pub bit_rate: Option<i64>,
    /// Release year, when known.
    pub year: Option<i64>,
    /// True for compilations and various-artists sets.
    pub is_compilation: bool,
    /// True when the album has art of its own: a folder image or an
    /// embedded picture.
    pub cover_available: bool,
    /// True when the server knows the cover routes the web UI would ask
    /// answer 404: no art of its own, and no release group, or one whose
    /// cover is known missing with no other copy's art standing in. False
    /// means ask.
    pub art_missing: bool,
    /// Import time, unix seconds.
    pub date_added: Option<f64>,
    /// True when the caller favorited this album.
    pub favorite: bool,
    /// The album's open MusicBrainz contribution, if any.
    pub contribution_id: Option<String>,
    /// That contribution's state: `draft`, `ready`, `seeded`, `verifying`
    /// or `needs_review`.
    pub contribution_state: Option<String>,
    /// First indexed track title (disc and track order), set on album detail
    /// and copy listings so copies of the same album can be told apart.
    pub sample_track_title: Option<String>,
    /// Short edition summary (year, country, format, disambiguation) read from
    /// locally cached release metadata when present; set on album detail and
    /// copy listings only.
    pub edition_label: Option<String>,
}

/// A library album with whether the caller favorited it and whether its
/// cover is known missing.
impl From<(AlbumRecord, bool, bool)> for AlbumView {
    fn from((album, favorite, art_missing): (AlbumRecord, bool, bool)) -> Self {
        Self {
            id: album.id,
            title: album.title,
            artist_name: album.artist_name,
            artist_id: album.artist_id,
            release_group_mbid: album.release_group_mbid,
            release_mbid: album.release_mbid,
            artist_mbid: album.artist_mbid,
            identity_state: identity_state(album.linked),
            guess_contradicted: album.guess_contradicted,
            track_count: album.track_count,
            expected_track_count: None,
            unowned_count: None,
            total_duration_seconds: album.total_duration_seconds,
            total_size_bytes: album.total_size_bytes,
            format: album.format,
            bit_rate: album.bit_rate,
            year: album.year,
            is_compilation: album.is_compilation,
            cover_available: album.cover_available,
            art_missing,
            date_added: album.date_added,
            favorite,
            contribution_id: album.contribution_id,
            contribution_state: album.contribution_state,
            sample_track_title: None,
            edition_label: None,
        }
    }
}

/// Why library management leaves an album's files alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ManagementHoldView {
    /// `your_choice` when a person chose to leave the album unmanaged.
    /// Otherwise why DroppedNeedle stepped back by itself: `files_changed`
    /// (its files were changed outside DroppedNeedle), `retag_followed`
    /// (it was retagged outside DroppedNeedle), `run_undone` (a person
    /// undid DroppedNeedle's changes to it) or `replaced_hands_off` (its
    /// files appeared beside a hands-off album in the scan that saw that
    /// album's files go).
    pub kind: String,
    /// Since when, unix milliseconds.
    pub held_at: i64,
    /// For `your_choice`: the exclusion's revision, which re-enabling
    /// management echoes.
    pub exclusion_revision: Option<i64>,
    /// True while the album waits for its turn after every album was
    /// handed back at once.
    pub handing_back: bool,
}

/// One catalog album with what its own page shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlbumDetailView {
    #[serde(flatten)]
    pub album: AlbumView,
    /// Set when library management leaves this album's files alone.
    pub management_hold: Option<ManagementHoldView>,
    /// The album row's revision, which a change to its grouping and its
    /// removal echo.
    pub row_revision: i64,
    /// Moves when the album is renamed or a track joins or leaves it. A
    /// removal sends it back beside `row_revision`.
    pub listing_revision: i64,
    /// The album's pending identification review, if any.
    pub pending_review_id: Option<String>,
    /// True when automatic rescans leave this album's track grouping fixed.
    pub grouping_locked: bool,
    /// True when the album has no files and can be forgotten by an admin.
    pub can_forget: bool,
}

/// One page of catalog albums.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlbumPage {
    /// Server-wide play totals for this page. Administrators only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_plays: Option<HashMap<String, u64>>,
    /// This page of albums.
    pub items: Vec<AlbumView>,
    /// Albums matching the filter, all pages.
    pub total: u64,
    /// Pass as `after` for the next page; absent on the last page.
    pub next: Option<String>,
}

/// Which way a list runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListOrder {
    /// Smallest or earliest first.
    Asc,
    /// Largest or latest first.
    Desc,
}

/// How the album list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumListSort {
    /// All listeners’ plays. Administrators only.
    ServerPlays,
    /// Title.
    Name,
    /// Import time.
    DateAdded,
    /// Release year, unknowns last.
    Year,
    /// Album artist.
    Artist,
    /// One shuffle per walk, kept across its pages.
    Random,
    /// Oldest imports first.
    Rediscover,
}

/// How the artist list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtistListSort {
    /// Display name.
    Name,
    /// Albums the artist leads.
    AlbumCount,
    /// Albums the artist appears on without leading.
    AppearanceCount,
    /// The caller's plays filed under the artist.
    MyPlays,
    /// Server-wide plays filed under the artist. Administrators only.
    ServerPlays,
    /// First import time.
    DateAdded,
}

/// Which artists the artist list covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtistListScope {
    /// Every credited artist.
    All,
    /// Artists leading at least one album.
    AlbumArtists,
    /// Artists appearing without leading, and album artists who also
    /// appear on albums someone else leads.
    Contributors,
}

/// How the track list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackListSort {
    /// All listeners’ plays. Administrators only.
    ServerPlays,
    /// Title.
    Title,
    /// Import time.
    DateAdded,
    /// Track artist, then album, disc and track number.
    Artist,
    /// Album, then disc and track number.
    Album,
    /// One shuffle per walk, kept across its pages.
    Random,
}

/// Whether a list keeps the items in its `formats` or the ones in none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormatMode {
    /// Only items in one of the formats.
    With,
    /// Only items in none of them.
    Without,
}

/// Which side of `min_tracks` a list keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TracksMode {
    /// `min_tracks` tracks or more.
    AtLeast,
    /// Fewer than `min_tracks` tracks.
    Below,
}

/// Which side of `rating` a list keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RatingMode {
    /// `rating` stars or more.
    AtLeast,
    /// `rating` stars or fewer.
    AtMost,
}

/// Where a page of the album, artist or track list starts, and how long it
/// is. A page starts at the top, after a cursor, or at a position.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListPageQuery {
    /// Page size, default 50: 1-200 albums or artists, 1-500 tracks.
    pub limit: Option<i64>,
    /// The `next` of the page before, with the same filters, sort and
    /// order. Absent for the first page. Not with `offset` or `seed`.
    pub after: Option<String>,
    /// The position of the page's first row in the list, from 0, with the
    /// same filters, sort and order. At or past the end the page is empty.
    /// The page's `next` reads on from it. Not with `after`.
    pub offset: Option<i64>,
    /// The shuffle `sort=random` reads. Without one, a first page draws its
    /// own and its `next` carries it on; pass the same seed with every
    /// `offset` to read one shuffle by position. Not with `after`.
    pub seed: Option<u32>,
}

/// The first letter a name-sorted list files a row under, by the folded
/// text the list sorts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum LetterKey {
    /// No text, or a first character before `a`: digits, spaces and most
    /// punctuation.
    #[serde(rename = "#")]
    Hash,
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    /// A first character after `z`: other scripts, curly quotes, `{`, `~`,
    /// and letters folding keeps, such as `æ`.
    #[serde(rename = "other")]
    Other,
}

impl LetterKey {
    /// Every letter in ascending list order. The store counts rows per
    /// letter in this order.
    pub const ALL: [LetterKey; 28] = [
        Self::Hash,
        Self::A,
        Self::B,
        Self::C,
        Self::D,
        Self::E,
        Self::F,
        Self::G,
        Self::H,
        Self::I,
        Self::J,
        Self::K,
        Self::L,
        Self::M,
        Self::N,
        Self::O,
        Self::P,
        Self::Q,
        Self::R,
        Self::S,
        Self::T,
        Self::U,
        Self::V,
        Self::W,
        Self::X,
        Self::Y,
        Self::Z,
        Self::Other,
    ];
}

/// One letter of a list's index: where its rows start and how many there
/// are.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LetterBucket {
    /// The letter.
    pub key: LetterKey,
    /// The position of the letter's first row in the list, from 0: the
    /// `offset` that reads it.
    pub position: u64,
    /// The letter's rows, which follow one another from `position`.
    pub count: u64,
}

/// The letter index of a list sorted by a name, in the list's own order:
/// `#`, A to Z, then `other` ascending, the other way round descending.
/// Letters with no rows are left out, and a list sorted by anything else
/// has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LetterIndex {
    /// The letters holding rows, in the list's order.
    pub letters: Vec<LetterBucket>,
}

/// Album list filters and order. Unknown `sort` values fail with
/// INVALID_INPUT.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AlbumQuery {
    /// Include server-wide plays for this page. Administrators only.
    #[serde(default)]
    pub include_server_plays: bool,
    /// Only copies whose accepted edition has tracks no file holds, read
    /// from the release documents on file.
    pub missing_tracks: Option<bool>,
    /// Default `name`.
    pub sort: Option<AlbumListSort>,
    /// Default `asc`.
    pub order: Option<ListOrder>,
    /// Title/artist substring filter, case folded.
    pub q: Option<String>,
    /// Restrict to one album artist.
    pub artist_id: Option<String>,
    /// Restrict to one decade start year, e.g. 1990.
    pub decade: Option<i64>,
    /// Restrict to albums holding an indexed track tagged with this genre
    /// (case folded).
    pub genre: Option<String>,
    /// Restrict to albums released in or after this year (1800-2100).
    pub year_from: Option<i64>,
    /// Restrict to albums released in or before this year (1800-2100).
    pub year_to: Option<i64>,
    /// Restrict to albums whose primary track format is lossless (`true`) or
    /// lossy (`false`).
    pub lossless: Option<bool>,
    /// Restrict to one primary track format, e.g. `flac`. Blank reads as
    /// absent; matching is case-insensitive. `formats` wins when both are
    /// given.
    pub format: Option<String>,
    /// Primary track formats, comma-separated, e.g. `flac,mp3`; matching is
    /// case-insensitive. See `format_mode`.
    pub formats: Option<String>,
    /// Default `with`.
    pub format_mode: Option<FormatMode>,
    /// Only albums with at least this many indexed tracks, 1-10000. See
    /// `tracks_mode`.
    pub min_tracks: Option<u32>,
    /// Default `at_least`.
    pub tracks_mode: Option<TracksMode>,
    /// Only albums the caller rated, 1-5 stars. See `rating_mode`; albums
    /// they did not rate are left out.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites. Without `sort`, the newest favourite
    /// comes first, and `order=asc` puts the oldest first.
    pub favorites: Option<bool>,
}

/// Page query for an artist's albums and appearances.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CursorQuery {
    /// Page size, 1-1000. Default 200.
    pub limit: Option<i64>,
    /// The `next` of the page before. Absent for the first page.
    pub after: Option<String>,
}

/// Track list query for album and genre scopes.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// Page size, 1-1000. Default 200.
    pub limit: Option<i64>,
    /// Page start. Default 0.
    pub offset: Option<i64>,
}

/// One catalog artist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtistView {
    /// Local artist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Linked MusicBrainz artist id, when identified.
    pub artist_mbid: Option<String>,
    /// `local_only` or `linked`.
    pub identity_state: String,
    /// Albums where this artist is the album artist.
    pub album_count: u64,
    /// Streamable tracks credited to this artist.
    pub track_count: u64,
    /// Streamable tracks on albums this artist leads, whoever is credited
    /// on them.
    pub led_track_count: u64,
    /// Albums where this artist appears without leading.
    pub appearance_album_count: u64,
    /// Streamable tracks credited to this artist on albums led by someone
    /// else.
    pub appearance_track_count: u64,
    /// First import time, unix seconds.
    pub date_added: Option<f64>,
    /// True when the server knows the picture route the web UI would ask
    /// answers 404: a linked artist's picture is known missing, or an
    /// unlinked artist has no album art to draw from. False means ask.
    pub art_missing: bool,
    /// True when the caller favorited this artist.
    pub favorite: bool,
    /// MusicBrainz's short note on who this is ("US singer"), set only
    /// when another artist in the library has the same name.
    pub disambiguation: Option<String>,
}

/// A library artist with whether the caller favorited it and whether its
/// picture is known missing.
impl From<(ArtistRecord, bool, bool)> for ArtistView {
    fn from((artist, favorite, art_missing): (ArtistRecord, bool, bool)) -> Self {
        Self {
            id: artist.id,
            name: artist.name,
            artist_mbid: artist.artist_mbid,
            identity_state: identity_state(artist.linked),
            album_count: artist.album_count,
            track_count: artist.track_count,
            led_track_count: artist.led_track_count,
            appearance_album_count: artist.appearance_album_count,
            appearance_track_count: artist.appearance_track_count,
            date_added: artist.date_added,
            art_missing,
            favorite,
            disambiguation: artist.disambiguation,
        }
    }
}

/// One page of catalog artists, with scope totals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtistPage {
    /// This page of artists.
    pub items: Vec<ArtistView>,
    /// Artists matching the scope and filter, all pages.
    pub total: u64,
    /// Album artists in the catalog (ignores paging, honors `q`).
    pub album_artist_total: u64,
    /// Contributors in the catalog (ignores paging, honors `q`).
    pub contributor_total: u64,
    /// Pass as `after` for the next page; absent on the last page.
    pub next: Option<String>,
    /// The caller's plays filed under each artist on this page, keyed by
    /// artist ID: with `include_play_stats`, or sorted by `my_plays`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_stats: Option<HashMap<String, PlayStatView>>,
    /// Aggregate server play counts by artist ID, when requested by an admin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_plays: Option<HashMap<String, u64>>,
}

/// Whether a list page carries the caller's play figures.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PlayStatsQuery {
    /// Include the caller's play count and most recent play time for each
    /// item on this page.
    #[serde(default)]
    pub include_play_stats: bool,
    /// Include this page's server play counts. Administrators only.
    #[serde(default)]
    pub include_server_plays: bool,
}

/// Artist list filters and order.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistQuery {
    /// Default `name`.
    pub sort: Option<ArtistListSort>,
    /// Default `asc`.
    pub order: Option<ListOrder>,
    /// Name substring filter, case folded.
    pub q: Option<String>,
    /// Default `all`.
    pub scope: Option<ArtistListScope>,
    /// Only artists with at least this many indexed tracks in the library,
    /// 1-10000: the tracks credited to them and the tracks on the albums
    /// they lead, each once. The scope totals count the same artists. See
    /// `tracks_mode`.
    pub min_tracks: Option<u32>,
    /// Default `at_least`.
    pub tracks_mode: Option<TracksMode>,
    /// Only artists the caller rated, 1-5 stars. See `rating_mode`;
    /// artists they did not rate are left out.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites. Without `sort`, the newest favourite
    /// comes first, and `order=asc` puts the oldest first.
    pub favorites: Option<bool>,
}

/// One catalog track. Only streamable tracks are listed; missing or
/// excluded files read as absent (404 on the detail route).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TrackView {
    /// Local track id.
    pub id: String,
    /// Track title.
    pub title: String,
    /// Owning local album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Local track-artist id, when credited.
    pub artist_id: Option<String>,
    /// Album artist display name.
    pub album_artist_name: String,
    /// Local album-artist id of the owning album.
    pub album_artist_id: Option<String>,
    /// Linked MusicBrainz recording, when identified.
    pub recording_mbid: Option<String>,
    /// Linked release group of the owning album, when identified.
    pub release_group_mbid: Option<String>,
    /// Linked MusicBrainz id of the track artist (the album artist when
    /// the track carries no credit), when identified.
    pub artist_mbid: Option<String>,
    /// Linked MusicBrainz id of the album artist, when identified.
    pub album_artist_mbid: Option<String>,
    /// Disc number.
    pub disc_number: i64,
    /// Track number within the disc.
    pub track_number: i64,
    /// Release year, when known.
    pub year: Option<i64>,
    /// First genre tag, when tagged.
    pub genre: Option<String>,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
    /// Container or codec label, e.g. `flac`.
    pub format: String,
    /// Bit rate in kbit/s, when probed.
    pub bit_rate: Option<i64>,
    /// Sample rate, when probed.
    pub sample_rate: Option<i64>,
    /// Bit depth, when probed (lossless and PCM files).
    pub bit_depth: Option<i64>,
    /// Channel count, when probed.
    pub channels: Option<i64>,
    /// File size, bytes.
    pub file_size_bytes: i64,
    /// Import time, unix seconds.
    pub date_added: Option<f64>,
    /// True when the owning album has art of its own: a folder image or an
    /// embedded picture.
    pub cover_available: bool,
    /// The owning album's `art_missing`: true when the server knows its
    /// cover routes answer 404. False means ask.
    pub art_missing: bool,
    /// True when the caller favorited this track.
    pub favorite: bool,
    /// The track row's revision, which its removal echoes.
    pub row_revision: i64,
}

/// A library track with whether the caller favorited it and whether its
/// album's cover is known missing.
impl From<(TrackRecord, bool, bool)> for TrackView {
    fn from((track, favorite, art_missing): (TrackRecord, bool, bool)) -> Self {
        Self {
            id: track.id,
            title: track.title,
            album_id: track.album_id,
            album_title: track.album_title,
            artist_name: track.artist_name,
            artist_id: track.artist_id,
            album_artist_name: track.album_artist_name,
            album_artist_id: track.album_artist_id,
            recording_mbid: track.recording_mbid,
            release_group_mbid: track.release_group_mbid,
            artist_mbid: track.artist_mbid,
            album_artist_mbid: track.album_artist_mbid,
            disc_number: track.disc_number,
            track_number: track.track_number,
            year: track.year,
            genre: track.genre,
            duration_seconds: track.duration_seconds,
            format: track.format,
            bit_rate: track.bit_rate,
            sample_rate: track.sample_rate,
            bit_depth: track.bit_depth,
            channels: track.channels,
            file_size_bytes: track.file_size_bytes,
            date_added: track.date_added,
            cover_available: track.cover_available,
            art_missing,
            favorite,
            row_revision: track.row_revision,
        }
    }
}

/// One page of catalog tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TrackPage {
    /// This page of tracks.
    pub items: Vec<TrackView>,
    /// Tracks matching the filter, all pages.
    pub total: u64,
    /// Echo of the requested offset.
    pub offset: u64,
    /// Echo of the requested limit.
    pub limit: u64,
}

/// One page of the track list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TrackListPage {
    /// Server-wide play totals for this page. Administrators only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_plays: Option<HashMap<String, u64>>,
    /// This page of tracks.
    pub items: Vec<TrackView>,
    /// Tracks matching the filter, all pages.
    pub total: u64,
    /// Pass as `after` for the next page; absent on the last page.
    pub next: Option<String>,
    /// The caller's listening history, keyed by track ID, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_stats: Option<HashMap<String, PlayStatView>>,
}

/// One listener's recorded plays of a local track or artist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PlayStatView {
    /// Number of plays, including zero for an unplayed item.
    pub play_count: u64,
    /// Time of the most recent play in Unix seconds, or null for an unplayed item.
    pub last_played: Option<f64>,
}

/// Track list filters and order.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TrackQuery {
    /// Include server-wide plays for this page. Administrators only.
    #[serde(default)]
    pub include_server_plays: bool,
    /// Default `title`.
    pub sort: Option<TrackListSort>,
    /// Default `asc`.
    pub order: Option<ListOrder>,
    /// Title/artist/album substring filter, case folded.
    pub q: Option<String>,
    /// Restrict to one album.
    pub album_id: Option<String>,
    /// Restrict to one credited artist.
    pub artist_id: Option<String>,
    /// Restrict to one genre tag, case folded.
    pub genre: Option<String>,
    /// Track formats, comma-separated, e.g. `flac,mp3`; matching is
    /// case-insensitive. See `format_mode`.
    pub formats: Option<String>,
    /// Default `with`.
    pub format_mode: Option<FormatMode>,
    /// Restrict to tracks encoded in a lossless codec (`true`, including ALAC)
    /// or a lossy codec (`false`).
    pub lossless: Option<bool>,
    /// Only tracks the caller rated, 1-5 stars. See `rating_mode`; tracks
    /// they did not rate are left out.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites. Without `sort`, the newest favourite
    /// comes first, and `order=asc` puts the oldest first.
    pub favorites: Option<bool>,
    /// Include the caller's play count and most recent play time for each track on this page.
    #[serde(default)]
    pub include_play_stats: bool,
}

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
    /// would answer 404.
    pub art_missing: bool,
    /// Whether an open acquisition request already covers this release group.
    pub requested: bool,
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
    /// cover routes answer 404. False means ask.
    pub art_missing: bool,
    /// Container or codec label.
    pub format: String,
    /// Release year, when known.
    pub year: Option<i64>,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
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
}

/// A library track with why it was suggested and whether its album's
/// cover routes answer 404.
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
            year: track.year,
            duration_seconds: track.duration_seconds,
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

/// One lyric line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LyricLine {
    /// Line text.
    pub text: String,
    /// Line start, seconds, for synced lyrics.
    pub start_seconds: Option<f64>,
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
    /// Asked ids with an open acquisition request.
    pub requested_ids: Vec<String>,
    /// For each asked release group the library owns, how many of its
    /// tracks the library holds and how many its edition has.
    pub held_tracks: Vec<HeldTracks>,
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
    /// True when at least one streamable track is held.
    pub in_library: bool,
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
