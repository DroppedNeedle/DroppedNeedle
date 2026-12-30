//! Admin Audio Health diagnostics over `library_loudness_measurements`,
//! `media_playback_events`, and `library_audio_health_dismissals`.
//!
//! Surfaces v3 forensics backfill progress, distinct category & attention
//! counts, keyset-paged track findings (with optional album grouping), and
//! admin dismissals ("Known lo-fi / accepted master" or timestamped playback
//! failure clears). Never deletes or writes music files.

use std::collections::BTreeMap;
use std::sync::Arc;

use droppedneedle_auth::Admin;
use droppedneedle_kernel::clock::{Clock, SystemClock};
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
    pub tracks: Vec<AudioHealthItem>,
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
            AudioHealthAlbumGroup {
                album_id,
                album_title: first.album_title.clone(),
                artist_name: first.artist_name.clone(),
                category,
                track_count: tracks.len() as u64,
                median_cutoff_hz,
                median_confidence,
                latest_event_at,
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
        })
        .collect())
}
