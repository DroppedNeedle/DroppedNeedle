//! Admin Audio Health diagnostics over `library_loudness_measurements`,
//! `media_playback_events`, and `library_audio_health_dismissals`.
//!
//! Surfaces v3 forensics backfill progress, distinct category & attention
//! counts, keyset-paged track findings (with optional album grouping), and
//! admin dismissals ("Known lo-fi / accepted master" or timestamped playback
//! failure clears). Never deletes or writes music files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Admin;
use droppedneedle_kernel::clock::{Clock, SystemClock};
use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::spelled;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::loudness::FORENSICS_MIN_VERSION;
use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict, UnmeasurableReason};

pub mod sql;

#[cfg(test)]
mod tests;

/// Rolling lookback window for active playback failure radar (30 days).
pub const PLAYBACK_FAILURE_WINDOW_MS: i64 = 30 * 86_400_000;

/// Filter category for the admin Audio Health list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioHealthCategory {
    #[default]
    All,
    CorruptMd5,
    Unmeasurable,
    PlaybackFailed,
    SuspectTranscode,
    PaddedBitDepth,
    UpsampledHires,
}

impl AudioHealthCategory {
    /// Deterministic priority rank when merging `All` across categories.
    pub(crate) const fn rank(self) -> u8 {
        match self {
            Self::CorruptMd5 => 0,
            Self::Unmeasurable => 1,
            Self::PlaybackFailed => 2,
            Self::SuspectTranscode => 3,
            Self::PaddedBitDepth => 4,
            Self::UpsampledHires => 5,
            Self::All => 6,
        }
    }
}

/// Categories an administrator may dismiss ("Known lo-fi / accepted master")
/// or clear (`playback_failed` clears failures recorded before `dismissed_at`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioHealthDismissalCategory {
    SuspectTranscode,
    PaddedBitDepth,
    UpsampledHires,
    PlaybackFailed,
}

spelled!(AudioHealthDismissalCategory {
    SuspectTranscode => "suspect_transcode",
    PaddedBitDepth => "padded_bit_depth",
    UpsampledHires => "upsampled_hires",
    PlaybackFailed => "playback_failed",
});

/// Grouping mode for `GET /api/v3/library/management/audio-health`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioHealthGroupBy {
    #[default]
    Track,
    Album,
}

/// Keyset cursor for Audio Health pagination.
pub type AudioHealthCursor = (i64, String);

/// Backfill progress for v3 loudness & forensics measurement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct AudioHealthProgress {
    pub measured_v3: u64,
    pub total_indexed: u64,
    pub unmeasurable_count: u64,
}

/// Per-category finding counts across indexed library tracks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct AudioHealthCounts {
    pub corrupt_md5: u64,
    pub unmeasurable: u64,
    pub playback_failed: u64,
    pub suspect_transcode: u64,
    pub padded_bit_depth: u64,
    /// Informational count of upsampled hi-res tracks (never increments `attention_count`).
    pub upsampled_hires: u64,
    /// Distinct track count requiring attention (`corrupt_md5 ∪ unmeasurable ∪ playback_failed`).
    pub attention_count: u64,
    /// Distinct track count across all active non-dismissed findings.
    pub total_findings: u64,
}

/// Why an Audio Health finding cannot be targeted for replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplaceBlockReason {
    UnmatchedAlbum,
    MissingEdition,
    UnplacedTrack,
}

/// One track finding shown in the admin Audio Health list.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AudioHealthItem {
    pub category: AudioHealthCategory,
    pub track_id: String,
    pub album_id: String,
    pub track_title: String,
    pub album_title: String,
    pub artist_name: String,
    pub relative_path: String,
    pub file_format: Option<String>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    /// Timestamp (ms for measurements; playback event timestamp for failures).
    pub event_at: i64,
    pub unmeasurable_reason: Option<UnmeasurableReason>,
    pub flac_md5_status: Option<FlacMd5Status>,
    pub transcode_verdict: Option<TranscodeVerdict>,
    pub spectral_cutoff_hz: Option<i64>,
    pub transcode_confidence: Option<f64>,
    pub effective_bit_depth: Option<u8>,
    pub dr_score: Option<f64>,
    pub playback_fail_count: Option<u64>,
    pub replaceable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_block_reason: Option<ReplaceBlockReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
}

/// Album-grouped summary of Audio Health findings (`group_by=album`).
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AudioHealthAlbumGroup {
    pub album_id: String,
    pub album_title: String,
    pub artist_name: String,
    /// Highest-severity category present on this album.
    pub category: AudioHealthCategory,
    pub track_count: u64,
    pub median_cutoff_hz: Option<i64>,
    pub median_confidence: Option<f64>,
    pub latest_event_at: i64,
    pub replaceable: bool,
    pub replaceable_track_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_block_reason: Option<ReplaceBlockReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
    pub tracks: Vec<AudioHealthItem>,
}

/// One track resolved for targeted Audio Health replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedReplaceTarget {
    pub track_id: String,
    pub album_id: String,
    pub availability: String,
    pub artist_name: String,
    pub album_title: String,
    pub track_title: String,
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub release_track_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub block_reason: Option<ReplaceBlockReason>,
}

/// One page of Audio Health findings together with progress and category counts.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioHealthPage {
    pub items: Vec<AudioHealthItem>,
    pub albums: Option<Vec<AudioHealthAlbumGroup>>,
    pub next: Option<AudioHealthCursor>,
    pub progress: AudioHealthProgress,
    pub counts: AudioHealthCounts,
}

/// Target of a track-level or album-level Audio Health dismissal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DismissalTarget {
    Track(String),
    Album(String),
}

/// Error from Audio Health queries and dismissal writes.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AudioHealthError {
    #[error("the database is busy: {0}")]
    Busy(String),
    #[error("target not found")]
    NotFound,
    #[error("audio health query failed: {0}")]
    Failed(String),
}

impl From<DbError> for AudioHealthError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } | DbError::LaneClosed => Self::Busy(error.to_string()),
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for AudioHealthError {
    fn from(error: rusqlite::Error) -> Self {
        DbError::from(error).into()
    }
}

/// Audio Health diagnostics & dismissal service.
#[derive(Clone)]
pub struct AudioHealth {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl AudioHealth {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self::with_clock(db, Arc::new(SystemClock))
    }

    #[must_use]
    pub fn with_clock(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    /// Cheap distinct count of tracks needing admin attention (`corrupt_md5 ∪
    /// unmeasurable ∪ active unrecovered playback failures`), for
    /// `GET /api/v3/admin/problems`. Blocking.
    pub fn attention_count(&self) -> Result<u64, AudioHealthError> {
        let cutoff_ms = self
            .clock
            .now_ms()
            .saturating_sub(PLAYBACK_FAILURE_WINDOW_MS);
        self.db
            .read_blocking("library.audio_health_attention", |conn| {
                let corrupt_md5 = query_count_0(conn, sql::COUNT_CORRUPT_MD5.text())?;
                let unmeasurable = query_count_0(conn, sql::COUNT_UNMEASURABLE.text())?;
                let playback_failed_only =
                    query_count_1(conn, sql::COUNT_PLAYBACK_FAILED_ATTENTION.text(), cutoff_ms)?;
                Ok(corrupt_md5
                    .saturating_add(unmeasurable)
                    .saturating_add(playback_failed_only))
            })
    }

    /// Fetch backfill progress, distinct category counts, and one keyset-paged
    /// slice of findings for `category`. Blocking.
    pub fn list(
        &self,
        category: AudioHealthCategory,
        group_by: AudioHealthGroupBy,
        limit: usize,
        after: Option<AudioHealthCursor>,
    ) -> Result<AudioHealthPage, AudioHealthError> {
        let limit = limit.clamp(1, 100);
        let fetch_limit = (limit + 1) as i64;
        let cutoff_ms = self
            .clock
            .now_ms()
            .saturating_sub(PLAYBACK_FAILURE_WINDOW_MS);

        // Progress, category counts, and page rows share one WAL snapshot.
        self.db.read_blocking("library.audio_health", |conn| {
            let total_indexed = query_count_0(conn, sql::TOTAL_INDEXED.text())?;
            let measured_v3 = query_count_1(conn, sql::MEASURED_V3.text(), FORENSICS_MIN_VERSION)?;
            let corrupt_md5 = query_count_0(conn, sql::COUNT_CORRUPT_MD5.text())?;
            let unmeasurable = query_count_0(conn, sql::COUNT_UNMEASURABLE.text())?;
            let playback_failed =
                query_count_1(conn, sql::COUNT_PLAYBACK_FAILED.text(), cutoff_ms)?;
            let playback_failed_only =
                query_count_1(conn, sql::COUNT_PLAYBACK_FAILED_ATTENTION.text(), cutoff_ms)?;
            let suspect_transcode = query_count_0(conn, sql::COUNT_SUSPECT_TRANSCODE.text())?;
            let suspect_only = query_count_1(
                conn,
                sql::COUNT_SUSPECT_TRANSCODE_DISJOINT.text(),
                cutoff_ms,
            )?;
            let padded_bit_depth = query_count_0(conn, sql::COUNT_PADDED_BIT_DEPTH.text())?;
            let padded_only =
                query_count_1(conn, sql::COUNT_PADDED_BIT_DEPTH_DISJOINT.text(), cutoff_ms)?;
            let upsampled_hires = query_count_0(conn, sql::COUNT_UPSAMPLED_HIRES.text())?;
            let upsampled_only =
                query_count_1(conn, sql::COUNT_UPSAMPLED_HIRES_DISJOINT.text(), cutoff_ms)?;

            let attention_count = corrupt_md5
                .saturating_add(unmeasurable)
                .saturating_add(playback_failed_only);
            let total_findings = attention_count
                .saturating_add(suspect_only)
                .saturating_add(padded_only)
                .saturating_add(upsampled_only);

            let progress = AudioHealthProgress {
                measured_v3: measured_v3.min(total_indexed),
                total_indexed,
                unmeasurable_count: unmeasurable,
            };
            let counts = AudioHealthCounts {
                corrupt_md5,
                unmeasurable,
                playback_failed,
                suspect_transcode,
                padded_bit_depth,
                upsampled_hires,
                attention_count,
                total_findings,
            };

            let mut items = match category {
                AudioHealthCategory::All => {
                    let mut merged = Vec::new();
                    for cat in [
                        AudioHealthCategory::CorruptMd5,
                        AudioHealthCategory::Unmeasurable,
                        AudioHealthCategory::PlaybackFailed,
                        AudioHealthCategory::SuspectTranscode,
                        AudioHealthCategory::PaddedBitDepth,
                        AudioHealthCategory::UpsampledHires,
                    ] {
                        merged.extend(fetch_category(
                            conn,
                            cat,
                            true,
                            cutoff_ms,
                            after.as_ref(),
                            fetch_limit,
                        )?);
                    }
                    merged.sort_by(|a, b| {
                        b.event_at
                            .cmp(&a.event_at)
                            .then_with(|| b.track_id.cmp(&a.track_id))
                            .then_with(|| a.category.rank().cmp(&b.category.rank()))
                    });
                    let mut seen = std::collections::HashSet::new();
                    merged.retain(|item| seen.insert(item.track_id.clone()));
                    merged
                }
                single => {
                    fetch_category(conn, single, false, cutoff_ms, after.as_ref(), fetch_limit)?
                }
            };

            let has_more = items.len() > limit;
            items.truncate(limit);
            enrich_replaceability(conn, &mut items)?;
            let next = if has_more {
                items
                    .last()
                    .map(|item| (item.event_at, item.track_id.clone()))
            } else {
                None
            };
            let albums = (group_by == AudioHealthGroupBy::Album).then(|| group_by_album(&items));

            Ok(AudioHealthPage {
                items,
                albums,
                next,
                progress,
                counts,
            })
        })
    }

    /// Record or refresh a per-track or per-album dismissal ("Known lo-fi /
    /// accepted master" or timestamped playback failure clear). Blocking.
    pub fn dismiss(
        &self,
        _admin: &Admin,
        target: &DismissalTarget,
        category: AudioHealthDismissalCategory,
    ) -> Result<i64, AudioHealthError> {
        self.dismiss_inner(target, category)
    }

    pub(super) fn dismiss_inner(
        &self,
        target: &DismissalTarget,
        category: AudioHealthDismissalCategory,
    ) -> Result<i64, AudioHealthError> {
        let now = self.clock.now_ms();
        let target = target.clone();
        self.db.write_blocking(
            Lane::Foreground,
            "library.audio_health_dismiss",
            move |tx| {
                let exists: i64 = match &target {
                    DismissalTarget::Track(id) => tx
                        .prepare_cached(sql::TRACK_EXISTS.text())?
                        .query_row([id], |r| r.get(0))?,
                    DismissalTarget::Album(id) => tx
                        .prepare_cached(sql::ALBUM_EXISTS.text())?
                        .query_row([id], |r| r.get(0))?,
                };
                if exists == 0 {
                    return Err(AudioHealthError::NotFound);
                }
                match &target {
                    DismissalTarget::Track(id) => {
                        tx.prepare_cached(sql::UPSERT_TRACK_DISMISSAL.text())?
                            .execute(rusqlite::params![id, category, now])?;
                    }
                    DismissalTarget::Album(id) => {
                        tx.prepare_cached(sql::UPSERT_ALBUM_DISMISSAL.text())?
                            .execute(rusqlite::params![id, category, now])?;
                    }
                }
                Ok(now)
            },
        )
    }

    /// Remove an existing per-track or per-album dismissal. Blocking.
    pub fn undismiss(
        &self,
        _admin: &Admin,
        target: &DismissalTarget,
        category: AudioHealthDismissalCategory,
    ) -> Result<bool, AudioHealthError> {
        self.undismiss_inner(target, category)
    }

    pub(super) fn undismiss_inner(
        &self,
        target: &DismissalTarget,
        category: AudioHealthDismissalCategory,
    ) -> Result<bool, AudioHealthError> {
        let target = target.clone();
        self.db.write_blocking(
            Lane::Foreground,
            "library.audio_health_undismiss",
            move |tx| {
                let removed = match &target {
                    DismissalTarget::Track(id) => tx
                        .prepare_cached(sql::DELETE_TRACK_DISMISSAL.text())?
                        .execute(rusqlite::params![id, category])?,
                    DismissalTarget::Album(id) => tx
                        .prepare_cached(sql::DELETE_ALBUM_DISMISSAL.text())?
                        .execute(rusqlite::params![id, category])?,
                };
                Ok::<_, AudioHealthError>(removed > 0)
            },
        )
    }

    /// Resolve one or more tracks for targeted replacement in one read
    /// snapshot. Unknown ids are left out; duplicates are resolved once.
    pub async fn resolve_replace_targets(
        &self,
        track_ids: &[String],
    ) -> Result<Vec<ResolvedReplaceTarget>, AudioHealthError> {
        let unique = dedupe_ids(track_ids);
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .read("library.audio_health_replace_targets", move |conn| {
                let meta = track_replace_meta(conn, &unique)?;
                let mut album_ids: Vec<String> = Vec::new();
                let mut seen_albums = HashSet::new();
                for track_id in &unique {
                    if let Some(row) = meta.get(track_id)
                        && seen_albums.insert(row.local_album_id.clone())
                    {
                        album_ids.push(row.local_album_id.clone());
                    }
                }
                let identities = album_identities(conn, &album_ids)?;
                let mut resolved = Vec::with_capacity(unique.len());
                for track_id in unique {
                    let Some(row) = meta.get(&track_id) else {
                        continue;
                    };
                    let identity = identities.get(&row.local_album_id);
                    let (block_reason, disc, track, release_track_mbid, recording_mbid) =
                        evaluate_replaceability(identity, Some(row));
                    resolved.push(ResolvedReplaceTarget {
                        track_id,
                        album_id: row.local_album_id.clone(),
                        availability: row.availability.clone(),
                        artist_name: row.artist_name.clone(),
                        album_title: row.album_title.clone(),
                        track_title: row.title.clone(),
                        release_group_mbid: identity
                            .and_then(|identity| non_empty(identity.release_group_mbid.as_str())),
                        release_mbid: identity
                            .and_then(|identity| identity.release_mbid.as_deref())
                            .and_then(non_empty),
                        disc,
                        track,
                        release_track_mbid,
                        recording_mbid,
                        block_reason,
                    });
                }
                Ok::<_, AudioHealthError>(resolved)
            })
            .await
    }

    /// Resolve live album ids for lowered release-group MBIDs, chunked to
    /// 200 MBIDs per statement.
    pub async fn album_ids_by_groups(
        &self,
        release_group_mbids: &[String],
    ) -> Result<BTreeMap<String, Vec<String>>, AudioHealthError> {
        let unique = dedupe_ids(
            &release_group_mbids
                .iter()
                .map(|group| group.trim().to_ascii_lowercase())
                .collect::<Vec<_>>(),
        );
        if unique.is_empty() {
            return Ok(BTreeMap::new());
        }
        self.db
            .read("library.audio_health_album_ids_by_groups", move |conn| {
                let mut albums: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for chunk in unique.chunks(200) {
                    let mut stmt =
                        conn.prepare(&sql::album_ids_by_groups(ListLen::new(chunk.len())))?;
                    let rows = stmt.query_map(
                        rusqlite::params_from_iter(chunk),
                        sql::AlbumIdByGroupRow::read,
                    )?;
                    for row in rows {
                        let row = row?;
                        albums
                            .entry(row.group_mbid)
                            .or_default()
                            .push(row.local_album_id);
                    }
                }
                Ok::<_, AudioHealthError>(albums)
            })
            .await
    }
}

fn dedupe_ids(ids: &[String]) -> Vec<String> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            unique.push(trimmed.to_owned());
        }
    }
    unique
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn album_identities(
    conn: &rusqlite::Connection,
    album_ids: &[String],
) -> Result<HashMap<String, sql::AlbumIdentityRow>, AudioHealthError> {
    let mut identities = HashMap::new();
    for chunk in album_ids.chunks(200) {
        let mut stmt = conn.prepare(&sql::album_identities_by_ids(ListLen::new(chunk.len())))?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(chunk),
            sql::AlbumIdentityRow::read,
        )?;
        for row in rows {
            let row = row?;
            identities.insert(row.local_album_id.clone(), row);
        }
    }
    Ok(identities)
}

fn track_replace_meta(
    conn: &rusqlite::Connection,
    track_ids: &[String],
) -> Result<HashMap<String, sql::TrackReplaceMetaRow>, AudioHealthError> {
    let mut meta = HashMap::new();
    for chunk in track_ids.chunks(200) {
        let mut stmt = conn.prepare(&sql::track_replace_meta_by_ids(ListLen::new(chunk.len())))?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(chunk),
            sql::TrackReplaceMetaRow::read,
        )?;
        for row in rows {
            let row = row?;
            meta.insert(row.id.clone(), row);
        }
    }
    Ok(meta)
}

#[allow(clippy::type_complexity)]
fn evaluate_replaceability(
    identity: Option<&sql::AlbumIdentityRow>,
    meta: Option<&sql::TrackReplaceMetaRow>,
) -> (
    Option<ReplaceBlockReason>,
    Option<u32>,
    Option<u32>,
    Option<String>,
    Option<String>,
) {
    let Some(identity) = identity else {
        return (
            Some(ReplaceBlockReason::UnmatchedAlbum),
            None,
            None,
            None,
            None,
        );
    };
    if identity.release_group_mbid.trim().is_empty() || identity.is_named_group_differs != 0 {
        return (
            Some(ReplaceBlockReason::UnmatchedAlbum),
            None,
            None,
            None,
            None,
        );
    }
    if identity.has_custom_edition != 0
        || identity
            .release_mbid
            .as_deref()
            .is_none_or(|release| release.trim().is_empty())
    {
        return (
            Some(ReplaceBlockReason::MissingEdition),
            None,
            None,
            None,
            None,
        );
    }
    if identity.is_chosen_edition_unfitted != 0 {
        return (
            Some(ReplaceBlockReason::UnplacedTrack),
            None,
            None,
            None,
            None,
        );
    }
    let Some(meta) = meta else {
        return (
            Some(ReplaceBlockReason::UnplacedTrack),
            None,
            None,
            None,
            None,
        );
    };
    let release_track_mbid = meta
        .release_track_mbid
        .as_deref()
        .and_then(non_empty)
        .or_else(|| {
            meta.embedded_release_track_mbid
                .as_deref()
                .and_then(non_empty)
        });
    let recording_mbid = meta.recording_mbid.as_deref().and_then(non_empty);
    // Track-identity positions belong to the release that wrote them; a stale
    // edition's position must never poison the album's chosen `album_wanted`.
    let chosen_release = identity.release_mbid.as_deref().map(str::trim);
    let positions_match_release = meta
        .track_release_mbid
        .as_deref()
        .map(str::trim)
        .filter(|release| !release.is_empty())
        .is_some_and(|release| {
            chosen_release.is_some_and(|chosen| chosen.eq_ignore_ascii_case(release))
        });
    let disc_number = if positions_match_release {
        meta.medium_position.unwrap_or(meta.local_disc_number)
    } else {
        meta.local_disc_number
    };
    let track_number = if positions_match_release {
        meta.release_track_position
            .unwrap_or(meta.local_track_number)
    } else {
        meta.local_track_number
    };
    if disc_number < 1
        || track_number < 1
        || (release_track_mbid.is_none() && recording_mbid.is_none())
    {
        return (
            Some(ReplaceBlockReason::UnplacedTrack),
            None,
            None,
            release_track_mbid,
            recording_mbid,
        );
    }
    let (Ok(disc), Ok(track)) = (u32::try_from(disc_number), u32::try_from(track_number)) else {
        return (
            Some(ReplaceBlockReason::UnplacedTrack),
            None,
            None,
            release_track_mbid,
            recording_mbid,
        );
    };
    (
        None,
        Some(disc),
        Some(track),
        release_track_mbid,
        recording_mbid,
    )
}

fn enrich_replaceability(
    conn: &rusqlite::Connection,
    items: &mut [AudioHealthItem],
) -> Result<(), AudioHealthError> {
    if items.is_empty() {
        return Ok(());
    }
    let mut album_ids: Vec<String> = Vec::new();
    let mut seen_albums = HashSet::new();
    let mut track_ids: Vec<String> = Vec::new();
    let mut seen_tracks = HashSet::new();
    for item in items.iter() {
        if seen_albums.insert(item.album_id.clone()) {
            album_ids.push(item.album_id.clone());
        }
        if seen_tracks.insert(item.track_id.clone()) {
            track_ids.push(item.track_id.clone());
        }
    }
    let identities = album_identities(conn, &album_ids)?;
    let meta = track_replace_meta(conn, &track_ids)?;
    for item in items {
        let identity = identities.get(&item.album_id);
        item.release_group_mbid =
            identity.and_then(|identity| non_empty(identity.release_group_mbid.as_str()));
        item.release_mbid = identity
            .and_then(|identity| identity.release_mbid.as_deref())
            .and_then(non_empty);
        let (block_reason, _, _, _, _) =
            evaluate_replaceability(identity, meta.get(&item.track_id));
        item.replaceable = block_reason.is_none();
        item.replace_block_reason = block_reason;
    }
    Ok(())
}

fn group_by_album(items: &[AudioHealthItem]) -> Vec<AudioHealthAlbumGroup> {
    let mut by_album: BTreeMap<String, Vec<AudioHealthItem>> = BTreeMap::new();
    for item in items {
        by_album
            .entry(item.album_id.clone())
            .or_default()
            .push(item.clone());
    }
    let mut groups: Vec<AudioHealthAlbumGroup> = by_album
        .into_iter()
        .map(|(album_id, tracks)| {
            let first = &tracks[0];
            let category = tracks
                .iter()
                .map(|t| t.category)
                .min_by_key(|c| c.rank())
                .unwrap_or(first.category);
            let latest_event_at = tracks.iter().map(|t| t.event_at).max().unwrap_or(0);
            let mut cutoffs: Vec<i64> =
                tracks.iter().filter_map(|t| t.spectral_cutoff_hz).collect();
            cutoffs.sort_unstable();
            let median_cutoff_hz = median_i64(&cutoffs);
            let mut confs: Vec<f64> = tracks
                .iter()
                .filter_map(|t| t.transcode_confidence)
                .collect();
            confs.sort_by(f64::total_cmp);
            let median_confidence = median_f64(&confs).map(|v| (v * 100.0).round() / 100.0);
            let replaceable_track_count =
                tracks.iter().filter(|track| track.replaceable).count() as u64;
            let replaceable = replaceable_track_count > 0;
            let replace_block_reason = if replaceable {
                None
            } else {
                tracks.iter().find_map(|track| track.replace_block_reason)
            };
            let release_group_mbid = tracks
                .iter()
                .find_map(|track| track.release_group_mbid.clone());
            let release_mbid = tracks.iter().find_map(|track| track.release_mbid.clone());
            AudioHealthAlbumGroup {
                album_id,
                album_title: first.album_title.clone(),
                artist_name: first.artist_name.clone(),
                category,
                track_count: tracks.len() as u64,
                median_cutoff_hz,
                median_confidence,
                latest_event_at,
                replaceable,
                replaceable_track_count,
                replace_block_reason,
                release_group_mbid,
                release_mbid,
                tracks,
            }
        })
        .collect();
    groups.sort_by(|a, b| {
        b.latest_event_at
            .cmp(&a.latest_event_at)
            .then_with(|| a.category.rank().cmp(&b.category.rank()))
            .then_with(|| b.album_id.cmp(&a.album_id))
    });
    groups
}

fn median_i64(sorted: &[i64]) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2)
    }
}

fn median_f64(sorted: &[f64]) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    }
}

fn query_count_0(conn: &rusqlite::Connection, sql_text: &str) -> Result<u64, AudioHealthError> {
    let mut stmt = conn.prepare_cached(sql_text)?;
    let row = stmt.query_row([], sql::CountRow::read)?;
    Ok(u64::try_from(row.count).unwrap_or(0))
}

fn query_count_1(
    conn: &rusqlite::Connection,
    sql_text: &str,
    param: i64,
) -> Result<u64, AudioHealthError> {
    let mut stmt = conn.prepare_cached(sql_text)?;
    let row = stmt.query_row([param], sql::CountRow::read)?;
    Ok(u64::try_from(row.count).unwrap_or(0))
}

fn fetch_category(
    conn: &rusqlite::Connection,
    category: AudioHealthCategory,
    for_all: bool,
    cutoff_ms: i64,
    after: Option<&AudioHealthCursor>,
    limit: i64,
) -> Result<Vec<AudioHealthItem>, AudioHealthError> {
    let (first_sql, cursor_sql, takes_cutoff) = match (category, for_all) {
        (AudioHealthCategory::CorruptMd5, _) => (
            sql::LIST_CORRUPT_MD5_FIRST.text(),
            sql::LIST_CORRUPT_MD5_CURSOR.text(),
            false,
        ),
        (AudioHealthCategory::Unmeasurable, _) => (
            sql::LIST_UNMEASURABLE_FIRST.text(),
            sql::LIST_UNMEASURABLE_CURSOR.text(),
            false,
        ),
        (AudioHealthCategory::PlaybackFailed, false) => (
            sql::LIST_PLAYBACK_FAILED_FIRST.text(),
            sql::LIST_PLAYBACK_FAILED_CURSOR.text(),
            true,
        ),
        (AudioHealthCategory::PlaybackFailed, true) => (
            sql::LIST_PLAYBACK_FAILED_ALL_FIRST.text(),
            sql::LIST_PLAYBACK_FAILED_ALL_CURSOR.text(),
            true,
        ),
        (AudioHealthCategory::SuspectTranscode, false) => (
            sql::LIST_SUSPECT_TRANSCODE_FIRST.text(),
            sql::LIST_SUSPECT_TRANSCODE_CURSOR.text(),
            false,
        ),
        (AudioHealthCategory::SuspectTranscode, true) => (
            sql::LIST_SUSPECT_TRANSCODE_ALL_FIRST.text(),
            sql::LIST_SUSPECT_TRANSCODE_ALL_CURSOR.text(),
            true,
        ),
        (AudioHealthCategory::PaddedBitDepth, false) => (
            sql::LIST_PADDED_BIT_DEPTH_FIRST.text(),
            sql::LIST_PADDED_BIT_DEPTH_CURSOR.text(),
            false,
        ),
        (AudioHealthCategory::PaddedBitDepth, true) => (
            sql::LIST_PADDED_BIT_DEPTH_ALL_FIRST.text(),
            sql::LIST_PADDED_BIT_DEPTH_ALL_CURSOR.text(),
            true,
        ),
        (AudioHealthCategory::UpsampledHires, false) => (
            sql::LIST_UPSAMPLED_HIRES_FIRST.text(),
            sql::LIST_UPSAMPLED_HIRES_CURSOR.text(),
            false,
        ),
        (AudioHealthCategory::UpsampledHires, true) => (
            sql::LIST_UPSAMPLED_HIRES_ALL_FIRST.text(),
            sql::LIST_UPSAMPLED_HIRES_ALL_CURSOR.text(),
            true,
        ),
        (AudioHealthCategory::All, _) => return Ok(Vec::new()),
    };

    let rows: Vec<sql::HealthFindingRow> = match (takes_cutoff, after) {
        (false, None) => {
            let mut stmt = conn.prepare_cached(first_sql)?;
            let mapped = stmt.query_map([limit], sql::HealthFindingRow::read)?;
            mapped.collect::<Result<Vec<_>, _>>()?
        }
        (false, Some((ts, track_id))) => {
            let mut stmt = conn.prepare_cached(cursor_sql)?;
            let mapped = stmt.query_map(
                rusqlite::params![ts, track_id, limit],
                sql::HealthFindingRow::read,
            )?;
            mapped.collect::<Result<Vec<_>, _>>()?
        }
        (true, None) => {
            let mut stmt = conn.prepare_cached(first_sql)?;
            let mapped = stmt.query_map(
                rusqlite::params![cutoff_ms, limit],
                sql::HealthFindingRow::read,
            )?;
            mapped.collect::<Result<Vec<_>, _>>()?
        }
        (true, Some((ts, track_id))) => {
            let mut stmt = conn.prepare_cached(cursor_sql)?;
            let mapped = stmt.query_map(
                rusqlite::params![cutoff_ms, ts, track_id, limit],
                sql::HealthFindingRow::read,
            )?;
            mapped.collect::<Result<Vec<_>, _>>()?
        }
    };

    Ok(rows
        .into_iter()
        .map(|row| AudioHealthItem {
            category,
            track_id: row.track_id,
            album_id: row.album_id,
            track_title: row.track_title,
            album_title: row.album_title,
            artist_name: row.artist_name,
            relative_path: row.relative_path,
            file_format: row.file_format,
            sample_rate: row.sample_rate,
            bit_depth: row.bit_depth,
            event_at: row.event_at,
            unmeasurable_reason: row.unmeasurable_reason,
            flac_md5_status: row.flac_md5_status,
            transcode_verdict: row.transcode_verdict,
            spectral_cutoff_hz: row.spectral_cutoff_hz,
            transcode_confidence: row.transcode_confidence,
            effective_bit_depth: row.effective_bit_depth.and_then(|v| u8::try_from(v).ok()),
            dr_score: row.dr_score.map(|v| (v * 100.0).round() / 100.0),
            playback_fail_count: (category == AudioHealthCategory::PlaybackFailed)
                .then(|| u64::try_from(row.playback_fail_count).unwrap_or(0)),
            replaceable: false,
            replace_block_reason: None,
            release_group_mbid: None,
            release_mbid: None,
        })
        .collect())
}
