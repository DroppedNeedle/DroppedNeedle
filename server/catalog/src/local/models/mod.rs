//! Wire shapes for the library reads. All snake_case, all generated into
//! the OpenAPI doc; the frontend consumes the generated client, never copies.
//!
//! Counts are streamable-only throughout: tracks whose file is missing or
//! excluded never inflate album, artist, genre, or library totals. Favorite
//! flags and counts reflect the caller only, and so do the lists, counts and
//! totals: they show the caller's library unless `view` asks for another
//! part.

mod extras;
mod holdings;
mod lists;

pub use extras::*;
pub use holdings::*;
pub use lists::*;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::stores::{AlbumRecord, ArtistRecord, TrackRecord};

pub use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::tags::forensics::{
    AlbumIntegrityStatus, FlacMd5Status, TranscodeVerdict,
};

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
    /// How many of them the caller's library holds, when that is fewer though
    /// the album is `yours`: they have only some of its songs, or took some
    /// out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mine_track_count: Option<u64>,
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
    /// True when the album has art of its own: a manual, folder, or embedded
    /// picture.
    pub cover_available: bool,
    /// Local artwork version when the album has local or manual art (`?v=` cache key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_version: Option<i64>,
    /// True when the server knows the cover routes the web UI would ask
    /// have nothing: no art of its own, and no release group, or one whose
    /// cover is known missing with no other copy's art standing in. False
    /// means ask.
    pub art_missing: bool,
    /// Import time, unix seconds.
    pub date_added: Option<f64>,
    /// True when the caller favorited this album.
    pub favorite: bool,
    /// Where the album stands in the caller's library; `not_held` for one
    /// with no streamable track.
    pub place: LibraryPlace,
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
    /// Library-relative folder path of the album's files (parent directory
    /// of its first indexed track, or file name at library root). Set on
    /// album detail and copy listings for administrators only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
    /// Mean DR14 dynamic range score across v3-measured indexed tracks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dr_score: Option<f64>,
    /// Minimum track DR14 score across v3-measured indexed tracks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dr_min: Option<f64>,
    /// Maximum track DR14 score across v3-measured indexed tracks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dr_max: Option<f64>,
    /// Compact album mastering integrity status (`corrupt | suspect | padded | verified`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity_status: Option<AlbumIntegrityStatus>,
}

/// A library album with whether the caller favorited it, whether its cover
/// is known missing, and where it stands in their library.
impl From<(AlbumRecord, bool, bool, LibraryPlace)> for AlbumView {
    fn from(
        (album, favorite, art_missing, place): (AlbumRecord, bool, bool, LibraryPlace),
    ) -> Self {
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
            mine_track_count: None,
            expected_track_count: None,
            unowned_count: None,
            total_duration_seconds: album.total_duration_seconds,
            total_size_bytes: album.total_size_bytes,
            format: album.format,
            bit_rate: album.bit_rate,
            year: album.year,
            is_compilation: album.is_compilation,
            cover_available: album.cover_available,
            cover_version: album.art_version,
            art_missing,
            date_added: album.date_added,
            favorite,
            place,
            contribution_id: album.contribution_id,
            contribution_state: album.contribution_state,
            sample_track_title: None,
            edition_label: None,
            folder_path: None,
            dr_score: album.dr_score,
            dr_min: album.dr_min,
            dr_max: album.dr_max,
            integrity_status: album.integrity_status,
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
    /// has nothing: a linked artist's picture is known missing, or an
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
    /// cover routes have no art. False means ask.
    pub art_missing: bool,
    /// True when the caller favorited this track.
    pub favorite: bool,
    /// Where the song stands in the caller's library: as its album does, but
    /// for a song they took out, lack or wait for.
    pub place: LibraryPlace,
    /// The track row's revision, which its removal echoes.
    pub row_revision: i64,
    /// Library-relative file path. Administrators only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    /// Pleasurize/TT DR14 dynamic range score (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dr_score: Option<f64>,
    /// EBU R128 Loudness Range (LRA) in LU (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lra_lu: Option<f64>,
    /// ITU-R BS.1770-4 oversampled true peak in dBTP (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub true_peak_dbtp: Option<f64>,
    /// Peak-to-Loudness Ratio (`true_peak_dbtp - integrated_lufs`) in dB (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plr_db: Option<f64>,
    /// MSB-normalized effective bit depth (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_bit_depth: Option<u8>,
    /// FLAC STREAMINFO MD5 verification status (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flac_md5_status: Option<FlacMd5Status>,
    /// Spectral cutoff / transcode verdict (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcode_verdict: Option<TranscodeVerdict>,
    /// Measured upper spectral cutoff in Hz (v3 measurement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectral_cutoff_hz: Option<i64>,
    /// True when a >=24-bit integer lossless container holds <=16-bit PCM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth_padded: Option<bool>,
}

/// A library track with whether the caller favorited it, whether its album's
/// cover is known missing, where that album stands in their library, and
/// whether the caller is an administrator.
impl From<(TrackRecord, bool, bool, LibraryPlace, bool)> for TrackView {
    fn from(
        (track, favorite, art_missing, place, is_admin): (
            TrackRecord,
            bool,
            bool,
            LibraryPlace,
            bool,
        ),
    ) -> Self {
        let relative_path = is_admin
            .then_some(track.relative_path)
            .filter(|path| !path.trim().is_empty());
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
            place,
            row_revision: track.row_revision,
            relative_path,
            dr_score: track.dr_score,
            lra_lu: track.lra_lu,
            true_peak_dbtp: track.true_peak_dbtp,
            plr_db: track.plr_db,
            effective_bit_depth: track.effective_bit_depth,
            flac_md5_status: track.flac_md5_status,
            transcode_verdict: track.transcode_verdict,
            spectral_cutoff_hz: track.spectral_cutoff_hz,
            bit_depth_padded: track.bit_depth_padded,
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
    /// The album's tracks, on any page, whose recording is verified: a
    /// strict MusicBrainz match (accepted album, file placed on that
    /// release). Only these have other copies to find.
    pub verified_track_ids: Vec<String>,
}

/// The copies of one track's verified recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TrackCopies {
    /// The verified recording; `None`, with no copies, when the track's
    /// recording is not verified.
    pub recording_mbid: Option<String>,
    /// The asked track first, then its other playable copies; at most 200.
    pub copies: Vec<TrackCopy>,
    /// Whether the caller has automatic rating sharing turned on.
    pub sharing: bool,
}

/// One playable copy of a verified recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TrackCopy {
    /// The copy's track.
    pub track: TrackView,
    /// True for the track the copies were asked for.
    pub this_copy: bool,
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
