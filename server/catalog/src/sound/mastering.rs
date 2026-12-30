//! Shared Sound Engine helpers: mastering-aware duplicate copy preference,
//! restricted-user `may_play_on` pre-loading, and loudness (LUFS) lookups.

use std::collections::{HashMap, HashSet};

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::scope::track_places_on;
use droppedneedle_library::sound::{AlbumAllow, SoundTrack, SoundViewScope};
use droppedneedle_library::tags::loudness::BlockSummary;
use droppedneedle_media::stream::local_files::may_play_on;
use rusqlite::params;
use rusqlite::types::Value;

use super::{SoundApiError, sql};
use crate::local::view::LibraryView;
use crate::local::view::kept::mine_rows;

/// Metadata for a sibling recording copy evaluated by caller eligibility rules
/// before Mastering-Aware copy upgrades can swap a selected track.
pub(crate) struct MasteringCandidate<'a> {
    pub requested_track_id: &'a str,
    pub candidate_track_id: &'a str,
    pub local_album_id: &'a str,
    pub release_group_mbid: Option<&'a str>,
    pub artist_mbid: Option<&'a str>,
}

/// Fail-closed restricted playability check for `view=server`: when
/// `extra_playable` is `Some` (caller is restricted), returns `true` (blocked)
/// unless the track is in caller's own library (`own_allow`) OR explicitly
/// permitted by `extra_playable` (`may_play_on`).
#[inline]
pub(crate) fn is_restricted_unplayable(
    own_allow: Option<&AlbumAllow>,
    extra_playable: Option<&HashSet<String>>,
    track: &SoundTrack,
) -> bool {
    let Some(extra) = extra_playable else {
        return false;
    };
    let in_own = own_allow.is_some_and(|own| own.allows_track(track));
    !in_own && !extra.contains(&*track.track_id)
}

/// Lossless audio containers eligible for verified-lossless preference.
fn is_lossless_format(fmt: &str) -> bool {
    matches!(
        fmt,
        "flac" | "alac" | "wav" | "aiff" | "aif" | "wv" | "ape" | "dsf" | "dff" | "pcm"
    )
}

/// Rank a duplicate copy of the same recording for Mastering-Aware Sound Picks:
/// 1. Never corrupt (`flac_md5_status != 'fail'`, `outcome != 'unmeasurable'`) and never suspect transcode
/// 2. Verified clean lossless (measured, non-padded, `transcode_verdict != 'upsampled_hires'`)
/// 3. Lossless over lossy
/// 4. Higher measured Dynamic Range (`dr_score`, rounded to 0.1 dB)
/// 5. Prefer keeping the originally chosen track id on ties.
fn copy_quality_rank(row: &sql::MasteringCopyRow) -> (u8, u8, i32, u8) {
    let unmeasurable = row.measurement_outcome.as_deref() == Some("unmeasurable");
    let measured = row.measurement_outcome.as_deref() == Some("measured");
    let corrupt_or_suspect = row.flac_md5_status.as_deref() == Some("fail")
        || row.transcode_verdict.as_deref() == Some("suspect")
        || unmeasurable;
    let clean_tier = if corrupt_or_suspect { 0u8 } else { 1u8 };

    let lossless = is_lossless_format(&row.format);
    let verified_lossless = lossless
        && measured
        && !corrupt_or_suspect
        && row.transcode_verdict.as_deref() == Some("clean")
        && row.bit_depth_padded.unwrap_or(0) == 0;
    let format_tier = if verified_lossless {
        3u8
    } else if lossless
        && !corrupt_or_suspect
        && row.transcode_verdict.as_deref() != Some("upsampled_hires")
    {
        2u8
    } else if lossless {
        1u8
    } else {
        0u8
    };

    let dr_tenths = if measured {
        row.dr_score
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 10.0).round() as i32)
            .unwrap_or(-1)
    } else {
        -1
    };
    let original_tie = u8::from(row.candidate_track_id == row.requested_track_id);
    (clean_tier, format_tier, dr_tenths, original_tie)
}

/// Given a bounded list of selected `track_ids`, transparently upgrade any
/// track that has a verified lossless / higher-DR sibling copy of the exact
/// same `recording_mbid` within the caller's visible scope (and playable for
/// restricted users) that satisfies `eligible`. Preserves exact order and
/// avoids introducing duplicates or violating caller/mode invariants.
pub(crate) async fn prefer_best_mastered_copies_where(
    db: &Db,
    caller: &Principal,
    scope: SoundViewScope,
    now_ms: i64,
    track_ids: Vec<String>,
    require_on_server: bool,
    eligible: impl Fn(&MasteringCandidate<'_>) -> bool,
) -> Result<Vec<String>, SoundApiError> {
    if track_ids.is_empty() {
        return Ok(track_ids);
    }
    let ids_json =
        serde_json::to_string(&track_ids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let view = match scope {
        SoundViewScope::Mine => LibraryView::mine(caller),
        SoundViewScope::Server => LibraryView::everything(),
    };
    let restricted = scope == SoundViewScope::Server && caller.restricted();
    let caller_owned = caller.clone();
    let user_id = caller.user_id().to_owned();

    let rows = db
        .read("sound.mastering_copies", move |conn| {
            let mut rows = mine_rows(
                conn,
                &view,
                sql::mastering_copy_candidates,
                &[Value::Text(ids_json)],
                sql::MasteringCopyRow::read,
            )?;
            if rows.is_empty() {
                return Ok::<_, DbError>(rows);
            }
            if require_on_server {
                let tracks: Vec<(String, String)> = rows
                    .iter()
                    .map(|r| (r.candidate_track_id.clone(), r.local_album_id.clone()))
                    .collect();
                let places = track_places_on(conn, &caller_owned, &tracks)?;
                rows.retain(|r| {
                    r.candidate_track_id == r.requested_track_id
                        || places.get(&r.candidate_track_id).copied()
                            == Some(LibraryPlace::OnServer)
                });
            }
            if restricted && !rows.is_empty() {
                let cand_ids: Vec<String> =
                    rows.iter().map(|r| r.candidate_track_id.clone()).collect();
                let allowed = may_play_on(conn, &user_id, &cand_ids, now_ms)?;
                rows.retain(|r| allowed.contains(&r.candidate_track_id));
            }
            Ok(rows)
        })
        .await?;

    if rows.is_empty() {
        return Ok(track_ids);
    }

    Ok(select_best_mastered(track_ids, rows, eligible))
}

/// View-scoped mastering upgrade for background/clock mixes (`LibraryView`
/// already encapsulates the caller's own library rules), checking `eligible`
/// before swapping to a sibling recording copy.
pub(crate) async fn prefer_best_mastered_copies_in_view_where(
    db: &Db,
    view: &LibraryView,
    track_ids: &[String],
    eligible: impl Fn(&MasteringCandidate<'_>) -> bool,
) -> Result<Vec<String>, DbError> {
    if track_ids.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(ids_json) = serde_json::to_string(track_ids) else {
        return Ok(track_ids.to_vec());
    };
    let view = view.clone();
    let rows = db
        .read("sound.mastering_copies.view", move |conn| {
            mine_rows(
                conn,
                &view,
                sql::mastering_copy_candidates,
                &[Value::Text(ids_json)],
                sql::MasteringCopyRow::read,
            )
            .map_err(DbError::from)
        })
        .await?;
    if rows.is_empty() {
        return Ok(track_ids.to_vec());
    }
    Ok(select_best_mastered(track_ids.to_vec(), rows, eligible))
}

/// Account-scoped mastering upgrade for background jobs that only hold a
/// `user_id` (resolves `account_view` inside the same read snapshot), checking
/// `eligible` before swapping to a sibling recording copy.
pub(crate) async fn prefer_best_mastered_copies_for_account_where(
    db: &Db,
    user_id: &str,
    track_ids: &[String],
    eligible: impl Fn(&MasteringCandidate<'_>) -> bool,
) -> Result<Vec<String>, DbError> {
    if track_ids.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(ids_json) = serde_json::to_string(track_ids) else {
        return Ok(track_ids.to_vec());
    };
    let user = user_id.to_owned();
    let rows = crate::local::view::kept::read_account(
        db,
        "sound.mastering_copies.account",
        &user,
        sql::mastering_copy_candidates,
        vec![Value::Text(ids_json)],
        sql::MasteringCopyRow::read,
    )
    .await?;
    if rows.is_empty() {
        return Ok(track_ids.to_vec());
    }
    Ok(select_best_mastered(track_ids.to_vec(), rows, eligible))
}

fn select_best_mastered(
    track_ids: Vec<String>,
    rows: Vec<sql::MasteringCopyRow>,
    eligible: impl Fn(&MasteringCandidate<'_>) -> bool,
) -> Vec<String> {
    type QualityRank = (u8, u8, i32, u8);
    // Reserve every input track id so upgrading an earlier track never steals a
    // candidate id that already appears later in `track_ids`.
    let input_ids: HashSet<&str> = track_ids.iter().map(String::as_str).collect();
    let mut best_by_req: HashMap<String, (sql::MasteringCopyRow, QualityRank)> = HashMap::new();
    for row in rows {
        if row.candidate_track_id != row.requested_track_id {
            if input_ids.contains(row.candidate_track_id.as_str()) {
                continue;
            }
            let cand = MasteringCandidate {
                requested_track_id: &row.requested_track_id,
                candidate_track_id: &row.candidate_track_id,
                local_album_id: &row.local_album_id,
                release_group_mbid: row.release_group_mbid.as_deref(),
                artist_mbid: row.artist_mbid.as_deref(),
            };
            if !eligible(&cand) {
                continue;
            }
        }
        let rank = copy_quality_rank(&row);
        let req = row.requested_track_id.clone();
        match best_by_req.get(&req) {
            Some((existing, existing_rank))
                if rank < *existing_rank
                    || (rank == *existing_rank
                        && row.candidate_track_id >= existing.candidate_track_id) => {}
            _ => {
                best_by_req.insert(req, (row, rank));
            }
        }
    }

    let mut used: HashSet<String> = HashSet::with_capacity(track_ids.len());
    let mut out = Vec::with_capacity(track_ids.len());
    for id in track_ids {
        let chosen = match best_by_req.get(&id) {
            Some((best, _)) if !used.contains(&best.candidate_track_id) => {
                best.candidate_track_id.clone()
            }
            _ => id,
        };
        used.insert(chosen.clone());
        out.push(chosen);
    }
    out
}

/// For restricted users querying `view=server`, return the exact set of track
/// ids OUTSIDE their own `added` albums that pass canonical `may_play_on`
/// (live Jam + other users' readable playlists). Returns `None` for unrestricted
/// callers so zero extra SQL runs on the fast path.
pub(crate) async fn load_restricted_extra_playable(
    db: &Db,
    caller: &Principal,
    now_ms: i64,
) -> Result<Option<HashSet<String>>, SoundApiError> {
    if !caller.restricted() {
        return Ok(None);
    }
    let user_id = caller.user_id().to_owned();
    let allowed = db
        .read("sound.restricted_extra_playable", move |conn| {
            // Candidate tracks and `may_play_on` share one WAL snapshot.
            let candidates: Vec<String> = conn
                .prepare_cached(sql::RESTRICTED_EXTRA_CANDIDATES.text())?
                .query_map(params![&user_id, now_ms], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if candidates.is_empty() {
                return Ok::<_, DbError>(HashSet::new());
            }
            Ok(may_play_on(conn, &user_id, &candidates, now_ms)?)
        })
        .await?;
    Ok(Some(allowed))
}

/// Fetch integrated loudness in LUFS for a bounded set of track ids (measured
/// `BlockSummary` blocks when present, else `-18.0 - replaygain_track_gain`).
pub(crate) async fn load_lufs_for_tracks(
    db: &Db,
    track_ids: &[String],
) -> Result<HashMap<String, f32>, SoundApiError> {
    if track_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids_json =
        serde_json::to_string(track_ids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let rows = db
        .read("sound.track_loudness", move |conn| {
            conn.prepare_cached(sql::TRACK_LOUDNESS_BY_IDS.text())?
                .query_map([ids_json], sql::TrackLoudnessRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from)
        })
        .await?;

    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        let lufs = row
            .measured_blocks
            .as_deref()
            .and_then(|blocks| BlockSummary::decode(blocks).ok())
            .and_then(|summary| summary.loudness())
            .or_else(|| row.track_gain.map(|gain| -18.0 - gain));
        if let Some(val) = lufs
            && val.is_finite()
        {
            out.insert(row.track_id, val as f32);
        }
    }
    Ok(out)
}
