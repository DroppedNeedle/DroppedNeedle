//! Read-only admin Audio Health diagnostics over `library_loudness_measurements`
//! and `media_playback_events`.
//!
//! Surfaces v3 forensics backfill progress, category counts, and keyset-paged
//! findings across five sparse categories: corrupt FLAC MD5, unmeasurable files,
//! playback failures, suspect lossless transcodes, and padded 24-bit files.
//! Never deletes or writes music files.

use droppedneedle_kernel::db::{Db, DbError};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::loudness::FORENSICS_MIN_VERSION;
use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict, UnmeasurableReason};

pub mod sql;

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
}

impl AudioHealthCategory {
    /// Deterministic tie-breaker rank when merging `All` across categories.
    const fn rank(self) -> u8 {
        match self {
            Self::CorruptMd5 => 0,
            Self::Unmeasurable => 1,
            Self::PlaybackFailed => 2,
            Self::SuspectTranscode => 3,
            Self::PaddedBitDepth => 4,
            Self::All => 5,
        }
    }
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
    /// Quiet badge total: `corrupt_md5 + unmeasurable + playback_failed`.
    pub attention_count: u64,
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

/// One page of Audio Health findings together with progress and category counts.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioHealthPage {
    pub items: Vec<AudioHealthItem>,
    pub next: Option<AudioHealthCursor>,
    pub progress: AudioHealthProgress,
    pub counts: AudioHealthCounts,
}

/// Error from Audio Health queries.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AudioHealthError {
    #[error("the database is busy: {0}")]
    Busy(String),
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

/// Read-only Audio Health service.
#[derive(Clone)]
pub struct AudioHealth {
    db: Db,
}

impl AudioHealth {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Fetch backfill progress, category counts, and one keyset-paged slice of
    /// findings for `category`. Blocking.
    pub fn list(
        &self,
        category: AudioHealthCategory,
        limit: usize,
        after: Option<AudioHealthCursor>,
    ) -> Result<AudioHealthPage, AudioHealthError> {
        let limit = limit.clamp(1, 100);
        let fetch_limit = (limit + 1) as i64;

        // Progress, category counts, and page rows share one WAL snapshot.
        self.db.read_blocking("library.audio_health", |conn| {
            let total_indexed = query_count_0(conn, sql::TOTAL_INDEXED.text())?;
            let measured_v3 = query_count_1(conn, sql::MEASURED_V3.text(), FORENSICS_MIN_VERSION)?;
            let corrupt_md5 = query_count_0(conn, sql::COUNT_CORRUPT_MD5.text())?;
            let unmeasurable = query_count_0(conn, sql::COUNT_UNMEASURABLE.text())?;
            let playback_failed = query_count_0(conn, sql::COUNT_PLAYBACK_FAILED.text())?;
            let suspect_transcode = query_count_0(conn, sql::COUNT_SUSPECT_TRANSCODE.text())?;
            let padded_bit_depth = query_count_0(conn, sql::COUNT_PADDED_BIT_DEPTH.text())?;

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
                attention_count: corrupt_md5
                    .saturating_add(unmeasurable)
                    .saturating_add(playback_failed),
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
                    ] {
                        merged.extend(fetch_category(
                            conn,
                            cat,
                            true,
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
                    // The 5 `All` SQL branches are mutually disjoint by
                    // priority (`CorruptMd5 > Unmeasurable > PlaybackFailed >
                    // SuspectTranscode > PaddedBitDepth`); defensively dedupe
                    // strictly on cursor key `(event_at, track_id)`.
                    let mut seen = std::collections::HashSet::new();
                    merged.retain(|item| seen.insert((item.event_at, item.track_id.clone())));
                    merged
                }
                single => fetch_category(conn, single, false, after.as_ref(), fetch_limit)?,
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

            Ok(AudioHealthPage {
                items,
                next,
                progress,
                counts,
            })
        })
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
    after: Option<&AudioHealthCursor>,
    limit: i64,
) -> Result<Vec<AudioHealthItem>, AudioHealthError> {
    let (first_sql, cursor_sql) = match (category, for_all) {
        (AudioHealthCategory::CorruptMd5, _) => (
            sql::LIST_CORRUPT_MD5_FIRST.text(),
            sql::LIST_CORRUPT_MD5_CURSOR.text(),
        ),
        (AudioHealthCategory::Unmeasurable, _) => (
            sql::LIST_UNMEASURABLE_FIRST.text(),
            sql::LIST_UNMEASURABLE_CURSOR.text(),
        ),
        (AudioHealthCategory::PlaybackFailed, false) => (
            sql::LIST_PLAYBACK_FAILED_FIRST.text(),
            sql::LIST_PLAYBACK_FAILED_CURSOR.text(),
        ),
        (AudioHealthCategory::PlaybackFailed, true) => (
            sql::LIST_PLAYBACK_FAILED_ALL_FIRST.text(),
            sql::LIST_PLAYBACK_FAILED_ALL_CURSOR.text(),
        ),
        (AudioHealthCategory::SuspectTranscode, false) => (
            sql::LIST_SUSPECT_TRANSCODE_FIRST.text(),
            sql::LIST_SUSPECT_TRANSCODE_CURSOR.text(),
        ),
        (AudioHealthCategory::SuspectTranscode, true) => (
            sql::LIST_SUSPECT_TRANSCODE_ALL_FIRST.text(),
            sql::LIST_SUSPECT_TRANSCODE_ALL_CURSOR.text(),
        ),
        (AudioHealthCategory::PaddedBitDepth, false) => (
            sql::LIST_PADDED_BIT_DEPTH_FIRST.text(),
            sql::LIST_PADDED_BIT_DEPTH_CURSOR.text(),
        ),
        (AudioHealthCategory::PaddedBitDepth, true) => (
            sql::LIST_PADDED_BIT_DEPTH_ALL_FIRST.text(),
            sql::LIST_PADDED_BIT_DEPTH_ALL_CURSOR.text(),
        ),
        (AudioHealthCategory::All, _) => return Ok(Vec::new()),
    };

    let rows: Vec<sql::HealthFindingRow> = match after {
        None => {
            let mut stmt = conn.prepare_cached(first_sql)?;
            let mapped = stmt.query_map([limit], sql::HealthFindingRow::read)?;
            mapped.collect::<Result<Vec<_>, _>>()?
        }
        Some((ts, track_id)) => {
            let mut stmt = conn.prepare_cached(cursor_sql)?;
            let mapped = stmt.query_map(
                rusqlite::params![ts, track_id, limit],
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

#[cfg(test)]
mod tests {
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::test_support::ScratchDir;

    use super::*;

    #[test]
    fn audio_health_lists_all_five_categories_counts_and_cursor_pages() {
        let dir = ScratchDir::new("audio-health-test").expect("scratch dir");
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
        let db = Db::open_for_tests(&path).expect("test db");
        db.write_blocking(Lane::Background, "test.seed_health", |tx| {
            tx.execute_batch(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at) \
                 VALUES ('al1', 'r1', 'k1', 'Album', 'album', '00000000-0000-4000-8000-000000000002', 'Artist', 'artist', 'automatic', 1, 1); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, sample_rate, bit_depth, ingest_source, imported_at, membership_source) VALUES \
                   ('t1', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 1, 'rev1', 'Corrupt', 'corrupt', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
                   ('t2', 'al1', 'r1', '/m/02.flac', '02.flac', 'h2', 1000, 1, 'rev2', 'Truncated', 'truncated', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
                   ('t3', 'al1', 'r1', '/m/03.flac', '03.flac', 'h3', 1000, 1, 'rev3', 'Suspect', 'suspect', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
                   ('t4', 'al1', 'r1', '/m/04.flac', '04.flac', 'h4', 1000, 1, 'rev4', 'Padded', 'padded', 'Album', 'album', 'flac', 48000, 24, 'scan', 1, 'automatic'), \
                   ('t5', 'al1', 'r1', '/m/05.flac', '05.flac', 'h5', 1000, 1, 'rev5', 'PlayFail', 'playfail', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'); \
                 INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version, flac_md5_status, transcode_verdict, spectral_cutoff_hz, transcode_confidence, bit_depth_padded, effective_bit_depth, unmeasurable_reason) VALUES \
                   ('t1', 'rev1', 'measured', 0.9, X'01', 5000, 3, 'fail', 'clean', 21000, NULL, 0, 16, NULL), \
                   ('t2', 'rev2', 'unmeasurable', NULL, NULL, 4000, 3, NULL, NULL, NULL, NULL, NULL, NULL, 'truncated'), \
                   ('t3', 'rev3', 'measured', 0.9, X'01', 3000, 3, 'pass', 'suspect', 16000, 0.92, 0, 16, NULL), \
                   ('t4', 'rev4', 'measured', 0.9, X'01', 2000, 3, 'pass', 'clean', 21000, NULL, 1, 16, NULL), \
                   ('t5', 'rev5', 'measured', 0.9, X'01', 1000, 3, 'pass', 'clean', 21000, NULL, 0, 16, NULL); \
                 INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, artist_name, source, client, started_at, ended_at, listened_ms, ended_by, came_from, counted) VALUES \
                   ('e1', 'u1', 't5', 'PlayFail', 'Artist', 'local', 'web', 6000, 6500, 500, 'failed', 'album', 0), \
                   ('e2', 'u1', 't5', 'PlayFail', 'Artist', 'local', 'web', 7000, 7500, 500, 'failed', 'album', 0);",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("seed");

        let svc = AudioHealth::new(db);
        let page1 = svc.list(AudioHealthCategory::All, 2, None).expect("page 1");
        assert_eq!(page1.progress.total_indexed, 5);
        assert_eq!(page1.progress.measured_v3, 4);
        assert_eq!(page1.progress.unmeasurable_count, 1);
        assert_eq!(page1.counts.corrupt_md5, 1);
        assert_eq!(page1.counts.unmeasurable, 1);
        assert_eq!(page1.counts.playback_failed, 1);
        assert_eq!(page1.counts.suspect_transcode, 1);
        assert_eq!(page1.counts.padded_bit_depth, 1);
        assert_eq!(page1.counts.attention_count, 3);
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].track_id, "t5");
        assert_eq!(page1.items[0].playback_fail_count, Some(2));
        assert_eq!(page1.items[1].track_id, "t1");
        assert!(page1.next.is_some());

        let page2 = svc
            .list(AudioHealthCategory::All, 2, page1.next)
            .expect("page 2");
        assert_eq!(page2.items.len(), 2);
        assert_eq!(page2.items[0].track_id, "t2");
        assert_eq!(
            page2.items[0].unmeasurable_reason,
            Some(UnmeasurableReason::Truncated)
        );
        assert_eq!(page2.items[1].track_id, "t3");

        let page3 = svc
            .list(AudioHealthCategory::All, 2, page2.next)
            .expect("page 3");
        assert_eq!(page3.items.len(), 1);
        assert_eq!(page3.items[0].track_id, "t4");
        assert_eq!(page3.items[0].effective_bit_depth, Some(16));
        assert!(page3.next.is_none());
    }

    #[test]
    fn audio_health_excludes_pre_import_failures_clamps_progress_and_dedupes_across_pages() {
        let dir = ScratchDir::new("audio-health-edge-test").expect("scratch dir");
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
        let db = Db::open_for_tests(&path).expect("test db");
        db.write_blocking(Lane::Background, "test.seed_health_edges", |tx| {
            tx.execute_batch(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at) \
                 VALUES ('al1', 'r1', 'k1', 'Album', 'album', '00000000-0000-4000-8000-000000000002', 'Artist', 'artist', 'automatic', 1, 1); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, sample_rate, bit_depth, ingest_source, imported_at, membership_source, availability) VALUES \
                   ('t_multi', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 1, 'rev1', 'CorruptAndFailed', 'corruptandfailed', 'Album', 'album', 'flac', 48000, 24, 'scan', 1000, 'automatic', 'indexed'), \
                   ('t_padfail', 'al1', 'r1', '/m/02.flac', '02.flac', 'h2', 1000, 1, 'rev2', 'PaddedAndFailed', 'paddedandfailed', 'Album', 'album', 'flac', 48000, 24, 'scan', 1000, 'automatic', 'indexed'), \
                   ('t_mp3fail', 'al1', 'r1', '/m/05.mp3', '05.mp3', 'h5', 1000, 1, 'rev5', 'Mp3Failed', 'mp3failed', 'Album', 'album', 'mp3', 44100, NULL, 'scan', 1000, 'automatic', 'indexed'), \
                   ('t_oldfail', 'al1', 'r1', '/m/03.flac', '03.flac', 'h3', 1000, 1, 'rev3', 'PreImportFail', 'preimportfail', 'Album', 'album', 'flac', 44100, 16, 'scan', 5000, 'automatic', 'indexed'), \
                   ('t_missing', 'al1', 'r1', '/m/04.flac', '04.flac', 'h4', 1000, 1, 'rev4', 'MissingMeasured', 'missingmeasured', 'Album', 'album', 'flac', 44100, 16, 'scan', 1000, 'automatic', 'missing'); \
                 INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version, flac_md5_status, transcode_verdict, spectral_cutoff_hz, transcode_confidence, bit_depth_padded, effective_bit_depth) VALUES \
                   ('t_multi', 'rev1', 'measured', 0.9, X'01', 4000, 3, 'fail', 'suspect', 16000, 0.91, 1, 16), \
                   ('t_padfail', 'rev2', 'measured', 0.9, X'01', 3000, 3, 'pass', 'clean', 21000, NULL, 1, 16), \
                   ('t_mp3fail', 'rev5', 'measured', 0.9, X'01', 2500, 3, NULL, NULL, NULL, NULL, NULL, NULL), \
                   ('t_oldfail', 'rev3', 'measured', 0.9, X'01', 2000, 3, 'pass', 'clean', 21000, NULL, 0, 16), \
                   ('t_missing', 'rev4', 'measured', 0.9, X'01', 1500, 3, 'pass', 'clean', 21000, NULL, 0, 16); \
                 INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, artist_name, source, client, started_at, ended_at, listened_ms, ended_by, came_from, counted) VALUES \
                   ('e_multi', 'u1', 't_multi', 'CorruptAndFailed', 'Artist', 'local', 'web', 7000, 7500, 500, 'failed', 'album', 0), \
                   ('e_padfail', 'u1', 't_padfail', 'PaddedAndFailed', 'Artist', 'local', 'web', 6000, 6500, 500, 'failed', 'album', 0), \
                   ('e_mp3fail', 'u1', 't_mp3fail', 'Mp3Failed', 'Artist', 'local', 'web', 5000, 5500, 500, 'failed', 'album', 0), \
                   ('e_old', 'u1', 't_oldfail', 'PreImportFail', 'Artist', 'local', 'web', 1500, 2500, 500, 'failed', 'album', 0);",
            )?;
            Ok::<_, DbError>(())
        })
        .expect("seed");

        let svc = AudioHealth::new(db);
        // Walk `All` with page size 1 to force every single item across a page boundary.
        let p1 = svc.list(AudioHealthCategory::All, 1, None).expect("p1");
        // Progress clamps measured_v3 (5 raw rows incl. missing track) to total_indexed (4).
        assert_eq!(p1.progress.total_indexed, 4);
        assert_eq!(p1.progress.measured_v3, 4);
        // Pre-import failure (`e_old` at 2500 < imported_at 5000) must be excluded.
        assert_eq!(p1.counts.playback_failed, 3);
        assert_eq!(p1.counts.corrupt_md5, 1);
        assert_eq!(p1.counts.attention_count, 4);

        let mut all_items = p1.items;
        let mut cursor = p1.next;
        while let Some(next) = cursor {
            let page = svc
                .list(AudioHealthCategory::All, 1, Some(next))
                .expect("next page");
            all_items.extend(page.items);
            cursor = page.next;
        }
        // t_padfail (PlaybackFailed at 6500, outranking PaddedBitDepth at 3000),
        // t_mp3fail (measured non-FLAC with flac_md5_status = NULL, PlaybackFailed at 5500),
        // and t_multi (CorruptMd5 at 4000, outranking PlaybackFailed at 7500,
        // SuspectTranscode, and PaddedBitDepth) appear - zero cross-page duplicates!
        assert_eq!(all_items.len(), 3, "got {all_items:?}");
        assert_eq!(all_items[0].track_id, "t_padfail");
        assert_eq!(all_items[0].category, AudioHealthCategory::PlaybackFailed);
        assert_eq!(all_items[1].track_id, "t_mp3fail");
        assert_eq!(all_items[1].category, AudioHealthCategory::PlaybackFailed);
        assert_eq!(all_items[2].track_id, "t_multi");
        assert_eq!(all_items[2].category, AudioHealthCategory::CorruptMd5);

        // Single-category PlaybackFailed tab still lists all three post-import failures,
        // and excludes t_oldfail.
        let pf = svc
            .list(AudioHealthCategory::PlaybackFailed, 10, None)
            .expect("pf");
        let pf_ids: Vec<&str> = pf.items.iter().map(|i| i.track_id.as_str()).collect();
        assert_eq!(pf_ids, vec!["t_multi", "t_padfail", "t_mp3fail"]);
    }
}
