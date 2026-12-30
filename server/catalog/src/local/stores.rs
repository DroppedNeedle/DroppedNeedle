//! The domain structs the local catalog reads return (one per entity:
//! [`AlbumRecord`], [`ArtistRecord`], [`TrackRecord`]), their filters and
//! errors, and the lyrics port (the provider fetch sits behind it). The
//! store that fills them is [`super::store::LocalCatalog`]. Futures are
//! boxed by hand because `async fn` is not object-safe.
//!
//! Absence is `None` or an empty page, never failure. Counts are
//! streamable-only: tracks with `availability` other than `indexed` are
//! invisible to every method here.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use droppedneedle_kernel::db::DbError;
use droppedneedle_library::tags::forensics::{
    AlbumIntegrityStatus, FlacMd5Status, TranscodeVerdict,
};
use droppedneedle_library::tags::lyrics::Lyrics;
use thiserror::Error;

/// Boxed sendable future for object-safe async ports.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Every way a store call can fail. The string goes to the log only,
/// never the wire: handlers render the fixed 5xx body.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum StoreError {
    /// The database was too busy to answer in time. The string names the
    /// operation for the log; handlers answer 503 with `Retry-After`.
    #[error("database busy during {0}")]
    Busy(String),
    /// Anything unexpected. The string goes to the log only, never the wire.
    #[error("store failure: {0}")]
    Internal(String),
}

impl StoreError {
    /// A failed read named `operation`: busy stays busy, anything else is
    /// internal.
    pub(crate) fn db(operation: &str, error: DbError) -> Self {
        match error {
            DbError::Busy { .. } => Self::Busy(operation.to_owned()),
            error => Self::Internal(error.to_string()),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album sort orders the list methods accept.
    pub enum AlbumSort {
        /// All listeners' plays.
        ServerPlays,
        /// Title, case folded.
        Name,
        /// Import time.
        DateAdded,
        /// Original release date with indexed year as a fallback, undated albums last.
        Year,
        /// Album artist, case folded.
        Artist,
        /// One seeded shuffle per walk.
        Random,
        /// Oldest imports first.
        Rediscover,
        /// When the caller favorited it. Lists the caller's favourites only.
        Favorited,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Artist sort orders the list method accepts.
    pub enum ArtistSort {
        /// Display name, case folded.
        Name,
        /// Album-artist album count.
        AlbumCount,
        /// Albums the artist appears on without leading.
        AppearanceCount,
        /// The caller's plays filed under the artist.
        MyPlays,
        ServerPlays,
        /// First import time.
        DateAdded,
        /// When the caller favorited it. Lists the caller's favourites only.
        Favorited,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Track sort orders the list method accepts.
    pub enum TrackSort {
        /// All listeners' plays.
        ServerPlays,
        /// Title, case folded.
        Title,
        /// Import time.
        DateAdded,
        /// Track artist, then album, disc and track number.
        Artist,
        /// Album, then disc and track number.
        Album,
        /// One seeded shuffle per walk.
        Random,
        /// When the caller favorited it. Lists the caller's favourites only.
        Favorited,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Which artists a listing covers.
    #[derive(Default)]
    pub enum ArtistScope {
        /// Every credited artist.
        #[default]
        All,
        /// Artists leading at least one album.
        AlbumArtists,
        /// Artists appearing without leading, and album artists who also
        /// appear on albums someone else leads.
        Contributors,
        /// Artists leading an album or credited on a streamable track, which
        /// leaves out empty rows such as an unused placeholder.
        WithMusic,
    }
}

/// Album list filter, shared by the catalog and browse surfaces.
#[derive(Debug, Clone, Default)]
pub struct AlbumFilter {
    /// JSON array of the copies whose edition is missing tracks, when requested.
    pub missing_album_ids: Option<String>,
    /// Title/artist substring, case folded.
    pub q: Option<String>,
    /// Restrict to one album artist.
    pub artist_id: Option<String>,
    /// Restrict to one decade start year.
    pub decade: Option<i64>,
    /// Restrict to albums containing an indexed track tagged with this genre.
    pub genre: Option<String>,
    /// Restrict to albums released in or after this year.
    pub year_from: Option<i64>,
    /// Restrict to albums released in or before this year.
    pub year_to: Option<i64>,
    /// Restrict to albums whose primary format is lossless (`Some(true)`) or
    /// lossy (`Some(false)`).
    pub lossless: Option<bool>,
    /// Primary track formats, already lowercased: the albums in one of them,
    /// or with `without_formats` the albums in none. Empty: every format.
    pub formats: Vec<String>,
    /// Hide the albums in `formats` instead of keeping only them.
    pub without_formats: bool,
    /// Only albums with at least this many indexed tracks.
    pub min_tracks: Option<u32>,
    /// Read `min_tracks` the other way: only albums with fewer tracks.
    pub tracks_below: bool,
    /// Only albums one user rated within these stars.
    pub rating: Option<RatingBound>,
    /// Restrict to this user's favourites.
    pub favorites_of: Option<String>,
    /// Compound smart rules evaluated for one caller.
    pub rules: Option<AlbumRulesFilter>,
}

/// Compound smart rules evaluated for one caller over albums.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumRulesFilter {
    /// Whose ratings and favourites the rules read.
    pub user_id: String,
    /// Validated rule group.
    pub group: super::rules::AlbumRuleGroup,
}

/// Compound smart rules evaluated for one caller over artists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRulesFilter {
    /// Whose ratings and favourites the rules read.
    pub user_id: String,
    /// Validated rule group.
    pub group: super::rules::ArtistRuleGroup,
}

/// The stars a list keeps of one user's ratings: the items they rated
/// from `low` to `high`, both 1 to 5. An item they did not rate is never
/// kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatingBound {
    /// Whose ratings.
    pub user_id: String,
    /// The fewest stars kept.
    pub low: u8,
    /// The most stars kept.
    pub high: u8,
}

/// An artist list's track bound, rating, and smart rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistBounds {
    /// The track bound: at least this many tracks, the count the scope's
    /// cards show, or with `below` fewer.
    pub min_tracks: Option<u32>,
    /// Read `min_tracks` the other way.
    pub below: bool,
    /// Only artists one user rated within these stars.
    pub rating: Option<RatingBound>,
    /// Compound smart rules evaluated for one caller.
    pub rules: Option<ArtistRulesFilter>,
}

impl ArtistBounds {
    /// Whether nothing narrows the list.
    pub fn is_empty(&self) -> bool {
        self.min_tracks.is_none() && self.rating.is_none() && self.rules.is_none()
    }
}

/// Compound smart rules evaluated for one caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRulesFilter {
    /// Whose ratings, favourites, and listening history the rules read.
    pub user_id: String,
    /// Validated rule group.
    pub group: super::rules::TrackRuleGroup,
    /// Snapshot wall clock in Unix milliseconds used for `last_played` cutoffs.
    pub now_ms: i64,
    /// Whether sound analysis is currently enabled (fail-closed from settings).
    pub sound_enabled: bool,
}

/// Track list filter.
#[derive(Debug, Clone, Default)]
pub struct TrackFilter {
    /// Title/artist/album substring, case folded.
    pub q: Option<String>,
    /// Restrict to one album.
    pub album_id: Option<String>,
    /// Restrict to one credited artist.
    pub artist_id: Option<String>,
    /// Restrict to one genre tag, case folded.
    pub genre: Option<String>,
    /// Track formats, already lowercased: the tracks in one of them, or
    /// with `without_formats` the tracks in none. Empty: every format.
    pub formats: Vec<String>,
    /// Hide the tracks in `formats` instead of keeping only them.
    pub without_formats: bool,
    /// Restrict to lossless (`Some(true)`) or lossy (`Some(false)`) codecs.
    pub lossless: Option<bool>,
    /// Only tracks one user rated within these stars.
    pub rating: Option<RatingBound>,
    /// Restrict to this user's favourites.
    pub favorites_of: Option<String>,
    /// Compound smart rules evaluated for one caller.
    pub rules: Option<TrackRulesFilter>,
}

/// One library album with its streamable-only aggregates: what the album
/// projection reads, and what every wire album is built from.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumRecord {
    /// Local album id.
    pub id: String,
    /// Album title.
    pub title: String,
    /// Album artist display name.
    pub artist_name: String,
    /// Local album-artist id.
    pub artist_id: String,
    /// Linked release group, when identified.
    pub release_group_mbid: Option<String>,
    /// Linked exact release, when known.
    pub release_mbid: Option<String>,
    /// Linked artist id, when the artist is identified.
    pub artist_mbid: Option<String>,
    /// True when an identity row exists.
    pub linked: bool,
    /// True when the match is a guess its files' tags contradict
    /// (`NAMED_GROUP_DIFFERS`): it owns no group through that guess.
    pub guess_contradicted: bool,
    /// Streamable track count.
    pub track_count: u64,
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
    /// True for compilations.
    pub is_compilation: bool,
    /// True when the album has a folder image or an embedded picture.
    pub cover_available: bool,
    /// The version of the album's own art (a folder image or an embedded
    /// picture), when it has some. It goes up when the art changes.
    pub art_version: Option<i64>,
    /// Import time, unix seconds.
    pub date_added: Option<f64>,
    /// The album's open MusicBrainz contribution, if any.
    pub contribution_id: Option<String>,
    /// That contribution's state (`draft`, `ready`, `seeded`, ...).
    pub contribution_state: Option<String>,
    /// Mean DR14 score across v3-measured indexed tracks.
    pub dr_score: Option<f64>,
    /// Minimum track DR14 score across v3-measured indexed tracks.
    pub dr_min: Option<f64>,
    /// Maximum track DR14 score across v3-measured indexed tracks.
    pub dr_max: Option<f64>,
    /// Compact album mastering integrity status (`corrupt | suspect | padded | verified`).
    pub integrity_status: Option<AlbumIntegrityStatus>,
}

/// What only an album's own page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumPageState {
    /// The album row's revision, which a change to its grouping echoes.
    pub row_revision: i64,
    /// Moves when the album is renamed or a track joins or leaves it.
    pub listing_revision: i64,
    /// The newest pending identification review, if any.
    pub pending_review_id: Option<String>,
    /// True when rescans keep this album's track grouping fixed.
    pub grouping_locked: bool,
    /// True when the album has no indexed files and nothing holds it back from
    /// being forgotten.
    pub can_forget: bool,
}

/// Why library management leaves an album's files alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagementHoldRecord {
    /// `your_choice` for a person's own exclusion, else why the app
    /// stepped back: `files_changed`, `retag_followed`, `run_undone` or
    /// `replaced_hands_off`.
    pub kind: String,
    /// Since when, unix milliseconds.
    pub held_at: i64,
    /// Row revision of a person's exclusion.
    pub exclusion_revision: Option<i64>,
    /// True while the album waits for its turn to be handed back.
    pub handing_back: bool,
}

/// One library artist with its streamable-only aggregates: what the artist
/// projection and its counts read, and what every wire artist is built
/// from.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistRecord {
    /// Local artist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Linked MusicBrainz id, when identified.
    pub artist_mbid: Option<String>,
    /// True when an identity row exists.
    pub linked: bool,
    /// Albums led as album artist.
    pub album_count: u64,
    /// Streamable tracks credited.
    pub track_count: u64,
    /// Streamable tracks on albums this artist leads, whoever is credited
    /// on them.
    pub led_track_count: u64,
    /// Albums with an appearance but no lead.
    pub appearance_album_count: u64,
    /// Streamable tracks credited on albums led by someone else.
    pub appearance_track_count: u64,
    /// First import time, unix seconds.
    pub date_added: Option<f64>,
    /// MusicBrainz's note on the linked artist, while another record has
    /// the same name.
    pub disambiguation: Option<String>,
}

/// One streamable library track: what the track projection reads, and
/// what every wire track is built from.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackRecord {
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
    /// the track has no credit), when identified.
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
    /// Container or codec label.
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
    /// True when the owning album has a folder image or an embedded picture.
    pub cover_available: bool,
    /// The track row's revision.
    pub row_revision: i64,
    /// Library-relative file path.
    pub relative_path: String,
    /// Pleasurize/TT DR14 dynamic range score (v3 measurement).
    pub dr_score: Option<f64>,
    /// EBU R128 Loudness Range (LRA) in LU (v3 measurement).
    pub lra_lu: Option<f64>,
    /// ITU-R BS.1770-4 oversampled true peak in dBTP (v3 measurement).
    pub true_peak_dbtp: Option<f64>,
    /// Peak-to-Loudness Ratio (`true_peak_dbtp - integrated_lufs`) in dB (v3 measurement).
    pub plr_db: Option<f64>,
    /// MSB-normalized effective bit depth (v3 measurement).
    pub effective_bit_depth: Option<u8>,
    /// FLAC STREAMINFO MD5 verification status (v3 measurement).
    pub flac_md5_status: Option<FlacMd5Status>,
    /// Spectral cutoff / transcode verdict (v3 measurement).
    pub transcode_verdict: Option<TranscodeVerdict>,
    /// Measured upper spectral cutoff in Hz (v3 measurement).
    pub spectral_cutoff_hz: Option<i64>,
    /// True when a >=24-bit integer lossless container holds <=16-bit PCM.
    pub bit_depth_padded: Option<bool>,
}

/// The served window fields a music app port reads: the track id and its
/// duration, without hydrating the full track projection. On the 100k broad
/// 10k window it measured 30.17/31.32 ms p50/p95 against 66.92/68.39 ms for
/// full `TrackRecord` rows and the count walk (66.65/68.25 ms on the long
/// pool), keeping that 50 ms budget.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowTrack {
    /// Local track id.
    pub id: String,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
}

/// Library totals. Track and size totals count streamable tracks only.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatsRecord {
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
}

/// Library totals that live outside the catalog tables: the review
/// queue, unidentified albums and the last finished scan.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatsExtras {
    /// Identification reviews waiting on a person.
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
    /// When the last scan finished successfully, unix seconds.
    pub last_scan_at: Option<f64>,
}

/// The upgrade settings album status judges tracks against, read from the
/// download policy on every call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpgradePolicy {
    /// Tier a track must reach before it stops counting as an upgrade
    /// candidate, e.g. `lossless`.
    pub quality_cutoff: Option<String>,
    /// Whether upgrades are switched on at all.
    pub upgrade_allowed: bool,
}

impl UpgradePolicy {
    /// The download policy's upgrade settings now; upgrades off when it
    /// cannot be read.
    pub fn read(
        policy: &droppedneedle_kernel::runtime_config::Live<
            droppedneedle_kernel::runtime_config::sections::DownloadPolicy,
        >,
    ) -> Self {
        match policy.get() {
            Ok(policy) => Self {
                quality_cutoff: Some(policy.quality_cutoff.clone()),
                upgrade_allowed: policy.upgrade_allowed,
            },
            Err(error) => {
                tracing::warn!(%error, "download policy unreadable; album status shows no upgrades");
                Self::default()
            }
        }
    }
}

/// One genre with streamable-only counts.
#[derive(Debug, Clone, PartialEq)]
pub struct GenreRecord {
    /// Display name, representative casing.
    pub name: String,
    /// Folded name, the stable key.
    pub folded_name: String,
    /// Streamable tracks carrying this tag.
    pub track_count: u64,
    /// Albums holding at least one such track.
    pub album_count: u64,
}

/// One decade with its album count.
#[derive(Debug, Clone, PartialEq)]
pub struct DecadeRecord {
    /// Decade start year, e.g. 1990.
    pub decade: i64,
    /// Albums dated to this decade.
    pub album_count: u64,
    /// A local album with an artwork source, when one is known.
    pub cover_album_id: Option<String>,
}

/// Artist listing: page items, match total, album-artist total,
/// contributor total.
pub type ArtistListing = (Vec<ArtistRecord>, u64, u64, u64);

/// Where a page of a long list starts: the seed of a random order, and the
/// sort key of the last row already sent, or with no key the position of
/// the page's first row (0 on the first page).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct After {
    /// The shuffle seed; read by random orders only.
    pub seed: u32,
    /// The last sent row's sort key.
    pub key: Option<Vec<rusqlite::types::Value>>,
    /// The page's first row by position, read only without a key. The
    /// store reads the key of the row before it on the order's index, then
    /// pages on from that key as from a cursor.
    pub offset: u64,
}

/// The letters a name order files its rows under, in ascending order: `#`
/// (no text, or a first character before `a`), `a` to `z`, then everything
/// after `z`. A letter index is one count per letter.
pub const LETTERS: usize = 28;

/// One page of a long list: its rows, the list's total, and the last row's
/// sort key when more rows follow.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyedPage<T> {
    /// This page's rows.
    pub items: Vec<T>,
    /// Rows in the whole list.
    pub total: u64,
    /// The key to read on from; `None` on the last page.
    pub next: Option<Vec<rusqlite::types::Value>>,
}

/// Cached discography status and missing release-group candidates for one artist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistGapListing {
    /// Whether the artist's discography has been cached locally.
    pub listed: bool,
    /// Unowned candidate release groups in cached discography order (before
    /// applying the album gate).
    pub rows: Vec<ArtistGapRecord>,
}

/// One cached release group for an artist that the library does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistGapRecord {
    /// MusicBrainz release-group id.
    pub release_group_mbid: String,
    /// Release-group title.
    pub title: String,
    /// Credited artist name.
    pub artist_name: String,
    /// Primary release-group type (e.g. `Album`, `EP`), when known.
    pub primary_type: Option<String>,
    /// JSON-encoded secondary types as stored in `catalog_artist_albums`.
    pub secondary_types: String,
    /// JSON-encoded credited artist MusicBrainz ids, when known.
    pub credited_artist_mbids: Option<String>,
    /// First release date string, when known.
    pub first_release_date: Option<String>,
    /// Cached distinct listener count, when known.
    pub listeners: Option<i64>,
    /// Whether an open acquisition request already covers this release group.
    pub requested: bool,
}

/// A page of artists with the album-artist and contributor totals.
pub type ArtistKeyedListing = (KeyedPage<ArtistRecord>, u64, u64);

/// Lyrics reads for one track.
///
/// Production serves [`crate::lyrics::LyricsService`]: the lyrics
/// the track's file carries first, then the online lookup.
/// None is absence (the handler answers 404), never failure.
pub trait LyricsPort: Send + Sync {
    /// Stored lyrics for one streamable track id.
    fn get<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<Option<Lyrics>, StoreError>>;

    /// [`Self::get`] for a player app signed in as `user_id`, whose online
    /// lookups the service may cap. Uncapped unless the port caps them.
    fn get_for_app<'a>(
        &'a self,
        track_id: &'a str,
        _user_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Lyrics>, StoreError>> {
        self.get(track_id)
    }
}
