//! Shared types, constants, and error/status models for sound analysis and
//! in-memory sound search.

use std::time::{Duration, Instant};

use droppedneedle_kernel::db::DbError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::tags::CuratedSoundTag;
use crate::holdings::LibraryPlace;
use crate::tags::TrackFile;

/// The analysis every new row is written at. Bump it when the model or
/// anything in the audio preparation changes, the resampler's settings for
/// any rate included.
pub const ANALYSIS_VERSION: i64 = 1;

/// The model's name, as rows and the status say it.
pub const MODEL: &str = "MSD_musicnn";
/// Human-readable label for the embedded sound model shown in public UI surfaces.
pub const MODEL_LABEL: &str = "MSD MusiCNN";
/// Values in a track vector.
pub const EMBEDDING: usize = 200;
/// Tag scores.
pub const TAG_COUNT: usize = 50;

/// The tags the model scores, in its output order (musicnn's
/// `MSD_LABELS`).
pub const TAGS: [&str; TAG_COUNT] = [
    "rock",
    "pop",
    "alternative",
    "indie",
    "electronic",
    "female vocalists",
    "dance",
    "00s",
    "alternative rock",
    "jazz",
    "beautiful",
    "metal",
    "chillout",
    "male vocalists",
    "classic rock",
    "soul",
    "indie rock",
    "Mellow",
    "electronica",
    "80s",
    "folk",
    "90s",
    "chill",
    "instrumental",
    "punk",
    "oldies",
    "blues",
    "hard rock",
    "ambient",
    "acoustic",
    "experimental",
    "female vocalist",
    "guitar",
    "Hip-Hop",
    "70s",
    "party",
    "country",
    "easy listening",
    "sexy",
    "catchy",
    "funk",
    "electro",
    "heavy metal",
    "Progressive rock",
    "60s",
    "rnb",
    "indie pop",
    "sad",
    "House",
    "happy",
];

/// Seconds one track takes, rest included, before the loop has timed any
/// file here: 5.28 s of work for a 4-minute track on one core of a fast
/// desktop processor, doubled by the rest after it.
pub const SECONDS_PER_TRACK: f64 = 10.6;

/// The furthest a track may sound from the seed and still be listed.
/// Measured on dev's library (S4-01): the tenth neighbour's median is
/// 0.085, and 91 per cent of tracks have ten neighbours within it.
pub const CUT_OFF: f32 = 0.15;
/// Furthest an album centroid may sit from the seed album in `similar_albums`.
pub const ALBUM_CUT_OFF: f32 = 0.25;
/// Below this a track sounds very close: a third of the cut-off.
pub const VERY_CLOSE_UNDER: f32 = CUT_OFF / 3.0;
/// Below this a track sounds close: two thirds of the cut-off.
pub const CLOSE_UNDER: f32 = CUT_OFF * 2.0 / 3.0;
/// Two tracks this near sound the same: the second is another copy.
pub(crate) const SAME_SOUND: f32 = 0.01;
/// Most tracks by one artist in one list.
pub const PER_ARTIST: usize = 3;
/// A track's strongest tags, the ones two tracks can share.
pub const TOP_TAGS: usize = 5;

/// Decode a stored 200-float little-endian embedding blob.
pub(super) fn decode_vector(bytes: &[u8]) -> Option<Vec<f32>> {
    (bytes.len() == EMBEDDING * 4).then(|| {
        let (chunks, _) = bytes.as_chunks::<4>();
        chunks
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect()
    })
}

/// Decode a stored 200-float little-endian embedding blob directly into `out`
/// and normalise it to unit length in place. Returns `false` if the byte length
/// is wrong or the norm is not normal (zero, NaN, or infinite).
pub(super) fn decode_unit_into(bytes: &[u8], out: &mut [f32]) -> bool {
    if bytes.len() != EMBEDDING * 4 || out.len() != EMBEDDING {
        return false;
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut sum_sq = 0.0f32;
    for (slot, chunk) in out.iter_mut().zip(chunks.iter()) {
        let value = f32::from_le_bytes(*chunk);
        *slot = value;
        sum_sq += value * value;
    }
    let norm = sum_sq.sqrt();
    if !norm.is_normal() {
        return false;
    }
    for slot in out.iter_mut() {
        *slot /= norm;
    }
    true
}

/// What a track sounds like.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackSound {
    /// The mean of every patch's 200 values.
    pub vector: Vec<f32>,
    /// Each of the 50 tags' scores, 0 to 255.
    pub tags: Vec<u8>,
    /// Patches analysed.
    pub patches: usize,
    /// Seconds of audio analysed (at most the first 600).
    pub seconds: f64,
}

impl TrackSound {
    /// The vector as stored: 200 little-endian 32-bit floats.
    #[must_use]
    pub fn vector_bytes(&self) -> Vec<u8> {
        self.vector
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }
}

/// Why a file gave no sound.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Unanalysed {
    /// It could not be decoded, or stopped early.
    #[error("the file would not decode")]
    Undecodable,
    /// Shorter than one patch, about 3 seconds.
    #[error("the file is shorter than 3 seconds")]
    TooShort,
    /// It took longer than a file may.
    #[error("the file took too long to read")]
    OverTime,
    /// Asked to stop.
    #[error("stopped")]
    Stopped,
    /// The model failed, whatever the file.
    #[error("sound model: {0}")]
    Model(String),
    /// The audio preparation failed, whatever the file.
    #[error("audio preparation: {0}")]
    Front(String),
}

/// What works out one file's sound. The one implementation lives in the
/// `droppedneedle-sound` crate: keeping the ONNX runtime out of this crate
/// keeps its models and static constructors out of `droppedneedle-tool`,
/// which links the library but never analyses sound.
pub trait SoundEngine: Send {
    /// Load the model plans if they are not already resident.
    fn ensure_loaded(&mut self) -> Result<(), String>;
    /// Release resident model plans when caught up or switched off.
    fn unload(&mut self);
    /// Analyse one library audio file up to `deadline` or until `stop()`
    /// returns true.
    fn analyse_file(
        &self,
        file: TrackFile<'_>,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<TrackSound, Unanalysed>;
}

/// What analysing a file came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoundOutcome {
    /// Its sound was worked out.
    Analysed,
    /// It would not decode, or stopped early.
    Undecodable,
    /// It is shorter than one patch, about 3 seconds.
    TooShort,
    /// It took longer than a file may.
    OverTime,
}

droppedneedle_kernel::spelled!(SoundOutcome {
    Analysed => "analysed",
    Undecodable => "undecodable",
    TooShort => "too_short",
    OverTime => "over_time",
});

/// Why sound analysis did not finish.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SoundError {
    /// The database was too busy; nothing is lost and it is tried again.
    #[error("the database is busy: {0}")]
    Busy(String),
    /// A store fault, or a model that would not load or run.
    #[error("sound analysis: {0}")]
    Failed(String),
}

impl From<DbError> for SoundError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } | DbError::LaneClosed => Self::Busy(error.to_string()),
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for SoundError {
    fn from(error: rusqlite::Error) -> Self {
        DbError::from(error).into()
    }
}

/// Why the loop is waiting. It carries on by itself once the reason goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoundWaitReason {
    /// A library scan is running.
    Scan,
    /// The loudness loop has files to measure first.
    Loudness,
    /// Someone is playing music through a transcode.
    Streaming,
    /// The tracks left are under a library folder that is not there.
    FolderMissing,
    /// The library is switched off.
    LibraryOff,
    /// The sound analysis settings cannot be read.
    SettingsUnreadable,
}

/// What the loop is doing, as the status shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoundState {
    /// The switch is off.
    Off,
    /// Switched on, and the loop has not looked yet: it does within a
    /// minute.
    Starting,
    /// Analysing files.
    Running,
    /// Waiting for something; see the reason.
    Waiting,
    /// Paused by an admin.
    Paused,
    /// Every track that can be reached is analysed.
    Done,
}

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PassReport {
    /// Files read, analysed or not.
    pub read: usize,
    /// Rows written.
    pub kept: usize,
    /// Seconds of audio analysed.
    pub audio_seconds: f64,
    /// Time spent reading and analysing.
    pub spent: Duration,
    /// Nothing is due now.
    pub finished: bool,
    /// Why the pass stopped short, when something held it back.
    pub held_back: Option<SoundWaitReason>,
}

impl PassReport {
    pub(super) fn add(&mut self, other: &Self) {
        self.read += other.read;
        self.kept += other.kept;
        self.audio_seconds += other.audio_seconds;
        self.spent += other.spent;
    }

    /// One line on what a batch analysed and how fast, for the heat check.
    pub(super) fn log(&self) {
        if self.read == 0 {
            return;
        }
        let spent = self.spent.as_secs_f64();
        tracing::info!(
            files = self.read,
            kept = self.kept,
            audio_seconds = self.audio_seconds.round(),
            seconds = (spent * 100.0).round() / 100.0,
            seconds_per_file = (spent / self.read as f64 * 100.0).round() / 100.0,
            "track sound analysed"
        );
    }
}

/// One track's stored sound.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSound {
    pub track_id: String,
    /// The track vector: 200 values, not normalised.
    pub vector: Vec<f32>,
    /// The 50 tag scores in [`TAGS`] order, 0 to 255.
    pub tags: Vec<u8>,
}

/// Every analysed track's sound at the version reads answer from.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundVectors {
    pub analysis_version: i64,
    pub tracks: Vec<StoredSound>,
}

/// How much of the library is analysed at [`ANALYSIS_VERSION`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Indexed tracks under the library folders the settings name.
    pub tracks: u64,
    /// With a sound for their current bytes.
    pub analysed: u64,
    /// Read and found not analysable for their current bytes.
    pub not_analysed: u64,
}

impl Coverage {
    /// Tracks still to read.
    #[must_use]
    pub fn to_go(&self) -> u64 {
        self.tracks
            .saturating_sub(self.analysed + self.not_analysed)
    }
}

/// A cheap answer to "has the analysis changed", read without walking a
/// table. It differs whenever [`super::SoundAnalysis::vectors`] could answer
/// differently: this process kept or dropped rows (`changes`), updated an
/// existing row in place or dropped old versions (`full_reloads`), a row was
/// added (`newest_row`, its rowid), a commit changed catalog rows, such as
/// a scan reading a file again (its row stops counting) or a track going
/// (its row goes with it) (`catalog_revision`), or the switch moved
/// (`enabled`). A restart starts `changes` and `full_reloads` again, so a
/// reader keeps its mark in memory only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundMark {
    pub enabled: bool,
    pub catalog_revision: i64,
    pub newest_row: i64,
    pub changes: u64,
    pub full_reloads: u64,
}

/// The last file found not analysable, where it lies below its library
/// folder, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastNotAnalysed {
    pub relative_path: String,
    pub outcome: SoundOutcome,
}

/// Everything the settings card shows.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundStatus {
    pub state: SoundState,
    pub waiting_for: Option<SoundWaitReason>,
    pub coverage: Coverage,
    /// Seconds one track takes, rest included: measured here once the loop
    /// has timed files, else [`SECONDS_PER_TRACK`].
    pub seconds_per_track: f64,
    pub last_not_analysed: Option<LastNotAnalysed>,
}

/// How close a track or album sounds to the seed, in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Closeness {
    /// Under a third of the cut-off.
    VeryClose,
    /// Under two thirds of the cut-off.
    Close,
    /// Up to the cut-off.
    Further,
}

impl Closeness {
    /// The word for `distance`.
    #[must_use]
    pub fn of(distance: f32) -> Self {
        if distance < VERY_CLOSE_UNDER {
            Self::VeryClose
        } else if distance < CLOSE_UNDER {
            Self::Close
        } else {
            Self::Further
        }
    }
}

/// Display fields hydrated from SQLite only for the top returned hits.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackDisplay {
    pub track_id: String,
    pub title: String,
    pub artist_name: String,
    pub album_id: String,
    pub album_title: Option<String>,
    pub duration_seconds: Option<f64>,
    pub disc_number: Option<i64>,
    pub track_number: Option<i64>,
    pub place: LibraryPlace,
    pub playable: bool,
}

/// What the sound bench is first tuned to.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchSeed {
    /// The analysis version serving now.
    pub analysis_version: i64,
    /// Whether any track has a sound at that version.
    pub analysed: bool,
    /// The most played analysed track, when there is one.
    pub seed: Option<BenchSeedTrack>,
}

/// The library track the sound bench is first tuned to.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchSeedTrack {
    /// The local track id.
    pub track_id: String,
    pub title: String,
    pub artist_name: String,
    /// The local album id.
    pub album_id: String,
    pub album_title: Option<String>,
    /// Its length in seconds, when known.
    pub duration_seconds: Option<f64>,
    /// True when the owning album is known to have no cover art.
    pub art_missing: bool,
}

/// One track a similarity search found.
#[derive(Debug, Clone, PartialEq)]
pub struct Neighbour {
    /// The library track.
    pub track_id: String,
    /// Its cosine distance from the seed.
    pub distance: f32,
    /// That distance in words.
    pub closeness: Closeness,
    /// The tags among both tracks' strongest, in the seed's order.
    pub shared_tags: Vec<&'static str>,
}

/// One album returned by [`super::SoundIndex::similar_albums`].
#[derive(Debug, Clone, PartialEq)]
pub struct SimilarAlbumHit {
    pub album_id: String,
    pub title: String,
    pub artist_name: String,
    pub release_group_mbid: Option<String>,
    pub art_missing: bool,
    pub analysed_count: u32,
    pub total_tracks: u32,
    pub distance: f32,
    pub closeness: Closeness,
    pub top_tags: Vec<CuratedSoundTag>,
}

/// Co-occurrence count for one curated tag under a caller's scope and selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagCount {
    pub tag: CuratedSoundTag,
    pub count: u32,
}

/// Summary returned by [`super::SoundSearch::tags_summary`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagsSummary {
    pub analysis_version: i64,
    pub matching_tracks: u32,
    pub tags: Vec<TagCount>,
}

/// One track returned by [`super::SoundIndex::track_tags_query`].
#[derive(Debug, Clone, PartialEq)]
pub struct TaggedTrackHit {
    pub track_id: String,
    pub score: f32,
    pub curated_tags: Vec<CuratedSoundTag>,
}

/// One track returned by [`super::SoundIndex::alchemy_in`].
#[derive(Debug, Clone, PartialEq)]
pub struct AlchemyHit {
    pub track_id: String,
    pub distance: f32,
    pub closeness: Closeness,
    pub shared_tags: Vec<&'static str>,
}

/// Ranked results and blended tags returned by [`super::SoundIndex::alchemy_in`].
#[derive(Debug, Clone, PartialEq)]
pub struct AlchemyResult {
    pub hits: Vec<AlchemyHit>,
    pub top_tags: Vec<CuratedSoundTag>,
}

/// Public sound analysis counts free of admin paths and per-user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundStatusCounts {
    pub enabled: bool,
    pub serving_version: i64,
    pub analysed_tracks: u64,
    pub failed_tracks: u64,
    pub albums_mapped: u64,
}

/// Interned artist entry inside [`super::SoundIndex`].
#[derive(Debug, Clone)]
pub struct SoundArtist {
    /// Canonical interning key (`"artist:<id>"` or `"name:<folded>"`).
    pub key: String,
    /// Display name.
    pub name: String,
    /// Lowercased MusicBrainz artist id, when known.
    pub mbid: Option<String>,
    /// Interned normalized artist token ids split on `;` and featuring markers
    /// (never `&`) so collaborations share tokens with solo credits.
    pub(crate) token_ids: Vec<u32>,
    /// True once `name` holds a non-empty canonical single-artist display name
    /// (from `local_artists.display_name` or a solo credit), skipping repeat
    /// upgrade checks and token parsing on cache hits.
    pub(crate) canonical: bool,
}

/// Interned album entry inside [`super::SoundIndex`].
#[derive(Debug, Clone)]
pub struct SoundAlbum {
    /// Local album id.
    pub id: String,
    /// Album title.
    pub title: String,
    /// Interned index into `SoundIndex::artists` (album artist).
    pub artist_idx: u32,
    /// Linked MusicBrainz release group id, lowercased, when known.
    pub release_group_mbid: Option<String>,
    /// Release year, when known (`local_albums.release_sort_date` / `year`).
    pub year: Option<i16>,
    /// True for compilations or `various_artists` album artists.
    pub is_various_artists: bool,
    /// Number of analysed tracks currently aggregated into this album's centroid.
    pub analysed_count: u32,
    /// Total indexed tracks on this album (`local_albums.indexed_track_count`).
    pub total_tracks: u32,
    /// True when `local_album_artwork` has no row for this album.
    pub art_missing: bool,
    /// Dense index into `SoundIndex::tracks` of the first analysed track by
    /// `(disc_number, track_number, track_id)`, for O(1) map inspection.
    pub sample_track_pos: Option<u32>,
}

/// Compact 16-byte recording identity key: parsed UUID bytes for valid
/// MusicBrainz recording MBIDs, or a deterministic 128-bit version-0 hash
/// (disjoint from RFC 4122/9562 v1..v8 UUIDs) for non-UUID embedded/test strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordingKey([u8; 16]);

impl RecordingKey {
    /// Parse a raw recording id string; empty or whitespace-only yields `None`.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(uuid) = uuid::Uuid::parse_str(trimmed) {
            return Some(Self(*uuid.as_bytes()));
        }
        let mut lo: u64 = 0xcbf2_9ce4_8422_2325;
        let mut hi: u64 = 0x8422_2325_cbf2_9ce4;
        for byte in trimmed.bytes() {
            let b = u64::from(byte.to_ascii_lowercase());
            lo = (lo ^ b).wrapping_mul(0x0000_0100_0000_01b3);
            hi = (hi ^ b.wrapping_add(0x9e)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&lo.to_le_bytes());
        bytes[8..].copy_from_slice(&hi.to_le_bytes());
        // Version nibble 0 stays strictly disjoint from standard v1..v8 UUIDs.
        bytes[6] &= 0x0F;
        Some(Self(bytes))
    }
}

/// Compact 64-byte inline per-track record inside [`super::SoundIndex`].
#[derive(Debug, Clone)]
pub struct SoundTrack {
    /// The library track (shared with `SoundIndex::at`).
    pub track_id: std::sync::Arc<str>,
    /// Its recording's MusicBrainz id or deterministic key, when known.
    pub(crate) recording: Option<RecordingKey>,
    /// 64-bit FNV-1a hash of [`title_key`], when non-empty.
    pub(crate) title_key_hash: Option<std::num::NonZeroU64>,
    /// Interned index into `SoundIndex::artists` (first credited track artist).
    pub artist_idx: u32,
    /// Interned index into `SoundIndex::albums`.
    pub album_idx: u32,
    /// Track duration in whole seconds, capped at `u16::MAX` (`0` = unknown).
    pub duration_s: u16,
    /// 14-bit bitmask of [`CuratedSoundTag`]s matching `library_track_sound_tags`.
    pub curated_mask: u16,
    /// Track number (`0` = unknown, capped at `u16::MAX`).
    pub track_number: u16,
    /// Disc number (`0` = unknown, capped at `u16::MAX`).
    pub disc_number: u16,
    /// Its strongest tags, strongest first.
    pub(crate) top_tags: [u8; TOP_TAGS],
}

const _: () = assert!(std::mem::size_of::<SoundTrack>() == 64);

impl SoundTrack {
    /// The names of its strongest tags, strongest first.
    #[must_use]
    pub fn top_tag_names(&self) -> Vec<&'static str> {
        self.top_tags
            .iter()
            .filter_map(|tag| TAGS.get(usize::from(*tag)).copied())
            .collect()
    }

    /// Whether this track carries a MusicBrainz recording id.
    #[must_use]
    pub fn has_recording(&self) -> bool {
        self.recording.is_some()
    }

    /// Whether this and `other` are versions of one song: the same
    /// recording, or the same title by the same artist.
    #[must_use]
    pub fn same_song(&self, other: &Self) -> bool {
        match (self.recording, other.recording) {
            (Some(a), Some(b)) if a == b => return true,
            _ => {}
        }
        self.title_key_hash.is_some()
            && self.title_key_hash == other.title_key_hash
            && self.artist_idx == other.artist_idx
    }

    /// The names of the tags among both tracks' strongest, in this one's order.
    pub(super) fn shared_tags(&self, other: &Self) -> Vec<&'static str> {
        self.top_tags
            .iter()
            .filter(|tag| other.top_tags.contains(tag))
            .filter_map(|tag| TAGS.get(usize::from(*tag)).copied())
            .collect()
    }
}

/// Deterministic 64-bit FNV-1a hash of [`title_key`], or `None` when the
/// folded title key is empty. Streams ASCII titles with zero heap allocations.
pub(crate) fn title_key_hash(title: &str) -> Option<std::num::NonZeroU64> {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    if title.is_ascii() {
        let cut = [title.find('('), title.find('['), title.find(" - ")]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(title.len());
        let mut hash = FNV_OFFSET;
        let mut wrote_any = false;
        let mut pending_space = false;
        for &byte in &title.as_bytes()[..cut] {
            if byte.is_ascii_alphanumeric() {
                if pending_space {
                    hash ^= u64::from(b' ');
                    hash = hash.wrapping_mul(FNV_PRIME);
                    pending_space = false;
                }
                hash ^= u64::from(byte.to_ascii_lowercase());
                hash = hash.wrapping_mul(FNV_PRIME);
                wrote_any = true;
            } else if wrote_any {
                pending_space = true;
            }
        }
        return if wrote_any {
            std::num::NonZeroU64::new(if hash == 0 { 1 } else { hash })
        } else {
            None
        };
    }

    let key = title_key(title);
    if key.is_empty() {
        return None;
    }
    let mut hash = FNV_OFFSET;
    for &byte in key.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    std::num::NonZeroU64::new(if hash == 0 { 1 } else { hash })
}

/// A title folded for comparing versions: lowercased, cut before a
/// bracket or a " - " (a remaster, a live take), letters and digits only.
#[must_use]
pub fn title_key(title: &str) -> String {
    let lower = title.to_lowercase();
    let cut = [lower.find('('), lower.find('['), lower.find(" - ")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(lower.len());
    lower[..cut]
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_key_hash_ascii_matches_unicode_and_recording_key_handles_uuid_and_non_uuid() {
        fn slow_hash(title: &str) -> Option<std::num::NonZeroU64> {
            let key = title_key(title);
            if key.is_empty() {
                return None;
            }
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for &byte in key.as_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            std::num::NonZeroU64::new(if hash == 0 { 1 } else { hash })
        }

        for title in [
            "",
            "   !!!  ",
            "Mysterons",
            "Mysterons (2024 Remaster)",
            "Mysterons [Live] - Bonus",
            "Song - Live at Brixton",
            "Rock & Roll, Pt. 2",
            "Beyoncé (Live)",
        ] {
            assert_eq!(title_key_hash(title), slow_hash(title), "{title:?}");
        }

        let u_lower = RecordingKey::parse("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let u_upper = RecordingKey::parse("  550E8400-E29B-41D4-A716-446655440000  ").unwrap();
        assert_eq!(u_lower, u_upper);
        let non_uuid_a = RecordingKey::parse("rec-s").unwrap();
        let non_uuid_b = RecordingKey::parse("REC-S").unwrap();
        let non_uuid_c = RecordingKey::parse("rec-e").unwrap();
        assert_eq!(non_uuid_a, non_uuid_b);
        assert_ne!(non_uuid_a, non_uuid_c);
        assert_ne!(non_uuid_a, u_lower);
        assert_eq!(non_uuid_a.0[6] >> 4, 0, "non-UUID hash stays version 0");
        assert_eq!(RecordingKey::parse("   "), None);
    }
}
