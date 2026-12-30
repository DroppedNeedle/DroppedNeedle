//! SQLite persistence and view-scoped reads for `catalog_time_mixes` and
//! `catalog_time_mix_tracks`.
//!
//! Writes happen ONLY inside `mixes::store::keep`'s single `ForgetCounts`-checked
//! transaction ([`replace_on_tx`]) and [`forget`]. Read paths (`kept_for_view`,
//! `kept_for_account`, `user_plays`, `user_timezone`) are strictly read-only
//! and hydrate tracks through `mixes::store::tracks_by_id*` so live
//! `LibraryView`, availability, and retired-album rules apply identically.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::{Db, DbError, writer::Lane};
use rusqlite::{OptionalExtension as _, Transaction, params};

use super::{BuiltTimeMix, ClockError, ClockMixTrack, ClockTimeMix, sql};
use crate::discover::cache::ForgetCounts;
use crate::discover::mixes;
use crate::discover::models::TimeSlot;
use crate::discover::sql::MixLibraryTrack;
use crate::local::view::LibraryView;

/// Stored Time-of-Day mix along with its day/timezone metadata.
#[derive(Debug, Clone)]
pub struct StoredTimeMix {
    pub mix: ClockTimeMix,
    pub timezone: String,
    pub built_at: i64,
}

/// Deterministic row id for `(user_id, slot)`.
pub(crate) fn time_mix_id(user_id: &str, slot: TimeSlot) -> String {
    format!("{user_id}:time:{}", slot.as_str())
}

/// Person `user_id`'s library plays since `since_ms` (Unix ms), using covering
/// index `idx_play_history_user_played_track` on the long-read pool so heavy
/// 365-day histories never stall short interactive reads.
pub(crate) async fn user_plays(
    db: &Db,
    user_id: &str,
    since_ms: i64,
) -> Result<Vec<(String, i64)>, ClockError> {
    let user = user_id.to_owned();
    let rows = db
        .read_long_async("discover.clock.plays", move |conn| {
            let rows = conn
                .prepare_cached(sql::USER_PLAYS_365.text())?
                .query_map(params![user, since_ms], sql::ClockPlayRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, DbError>(
                rows.into_iter()
                    .map(|row| (row.local_track_id, row.played_at.0))
                    .collect(),
            )
        })
        .await?;
    Ok(rows)
}

/// Person `user_id`'s stored IANA timezone preference, if set.
pub(crate) async fn user_timezone(db: &Db, user_id: &str) -> Result<Option<String>, DbError> {
    let user = user_id.to_owned();
    db.read("discover.clock.timezone", move |conn| {
        let tz = conn
            .prepare_cached(sql::USER_TIMEZONE.text())?
            .query_row([&user], |row| row.get::<_, Option<String>>(0))
            .optional()?
            .flatten();
        Ok(tz)
    })
    .await
}

/// Replace `user_id`'s stored Time-of-Day mixes inside the caller's
/// `ForgetCounts`-checked transaction (`mixes::store::keep`). Passing an empty
/// slice deletes any stale slots (for example when habits settle or sound
/// analysis turns off).
pub(crate) fn replace_on_tx(
    tx: &Transaction,
    user_id: &str,
    day: &str,
    timezone: &str,
    built_at: i64,
    mixes: &[BuiltTimeMix],
) -> rusqlite::Result<()> {
    tx.execute(sql::TIME_MIXES_DELETE.text(), [user_id])?;
    if mixes.is_empty() {
        return Ok(());
    }
    let mut mix_stmt = tx.prepare_cached(sql::TIME_MIX_INSERT.text())?;
    let mut track_stmt = tx.prepare_cached(sql::TIME_MIX_TRACK_INSERT.text())?;
    for mix in mixes {
        let id = time_mix_id(user_id, mix.slot);
        let top_tags = serde_json::to_string(&mix.top_tags).unwrap_or_else(|_| "[]".to_owned());
        let track_count = i64::try_from(mix.tracks.len()).unwrap_or(i64::MAX);
        mix_stmt.execute(params![
            id,
            user_id,
            mix.slot,
            day,
            timezone,
            built_at,
            mix.name,
            top_tags,
            track_count,
        ])?;
        for (pos, track) in mix.tracks.iter().enumerate() {
            let position = i64::try_from(pos).unwrap_or(i64::MAX);
            track_stmt.execute(params![
                id,
                position,
                track.kind,
                track.local_track_id,
                track.title,
                track.artist_name,
                track.artist_mbid,
                track.album_title,
                track.release_group_mbid,
            ])?;
        }
    }
    Ok(())
}

/// Read `user_id`'s kept Time-of-Day mixes, filtering tracks live through
/// `view` (a caller's `LibraryView`). Strictly read-only.
pub async fn kept_for_view(db: &Db, view: &LibraryView) -> Result<Vec<StoredTimeMix>, DbError> {
    let (headers, raw_tracks) = kept_stored(db, view.user_id()).await?;
    if headers.is_empty() {
        return Ok(Vec::new());
    }
    let ids = unique_ids(&raw_tracks);
    let live: HashMap<String, MixLibraryTrack> = mixes::store::tracks_by_id_in_view(db, view, &ids)
        .await?
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
    Ok(assemble_kept(headers, raw_tracks, &live))
}

/// Read `user_id`'s kept Time-of-Day mixes filtered through `user_id`'s own
/// account library view (used by background `discover.app_lists`).
pub async fn kept_for_account(db: &Db, user_id: &str) -> Result<Vec<StoredTimeMix>, DbError> {
    let (headers, raw_tracks) = kept_stored(db, user_id).await?;
    if headers.is_empty() {
        return Ok(Vec::new());
    }
    let ids = unique_ids(&raw_tracks);
    let live: HashMap<String, MixLibraryTrack> = mixes::store::tracks_by_id(db, user_id, &ids)
        .await?
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
    Ok(assemble_kept(headers, raw_tracks, &live))
}

async fn kept_stored(
    db: &Db,
    user_id: &str,
) -> Result<(Vec<sql::KeptTimeMixRow>, Vec<sql::StoredTimeMixTrackRow>), DbError> {
    let user = user_id.to_owned();
    db.read("discover.clock.kept_stored", move |conn| {
        // TIME_MIXES_KEPT and TIME_MIX_TRACKS_STORED share one WAL snapshot so headers and rows agree.
        let headers = conn
            .prepare_cached(sql::TIME_MIXES_KEPT.text())?
            .query_map([&user], sql::KeptTimeMixRow::read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if headers.is_empty() {
            return Ok((headers, Vec::new()));
        }
        let tracks = conn
            .prepare_cached(sql::TIME_MIX_TRACKS_STORED.text())?
            .query_map([&user], sql::StoredTimeMixTrackRow::read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((headers, tracks))
    })
    .await
}

fn unique_ids(tracks: &[sql::StoredTimeMixTrackRow]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(tracks.len());
    tracks
        .iter()
        .filter(|row| seen.insert(row.local_track_id.as_str()))
        .map(|row| row.local_track_id.clone())
        .collect()
}

fn assemble_kept(
    headers: Vec<sql::KeptTimeMixRow>,
    track_rows: Vec<sql::StoredTimeMixTrackRow>,
    live: &HashMap<String, MixLibraryTrack>,
) -> Vec<StoredTimeMix> {
    let mut by_mix: HashMap<String, Vec<ClockMixTrack>> = HashMap::new();
    for row in track_rows {
        let Some(live_row) = live.get(&row.local_track_id) else {
            continue;
        };
        by_mix.entry(row.mix_id).or_default().push(ClockMixTrack {
            kind: row.kind,
            local_track_id: row.local_track_id,
            album_id: live_row.album_id.clone(),
            title: row.title,
            artist_name: row.artist_name,
            artist_mbid: row.artist_mbid,
            album_title: row.album_title,
            release_group_mbid: row.release_group_mbid,
            file_format: live_row
                .file_format
                .as_ref()
                .map(|f| f.to_ascii_lowercase()),
            duration_seconds: live_row.duration_seconds,
        });
    }
    headers
        .into_iter()
        .map(|row| {
            let top_tags: Vec<String> = serde_json::from_str(&row.top_tags).unwrap_or_default();
            let tracks = by_mix.remove(&row.id).unwrap_or_default();
            StoredTimeMix {
                mix: ClockTimeMix {
                    id: row.id,
                    slot: row.slot,
                    name: row.name,
                    day: row.day,
                    top_tags,
                    tracks,
                },
                timezone: row.timezone,
                built_at: row.built_at.0,
            }
        })
        .collect()
}

/// Remove every stored Time-of-Day mix of `user_id`'s ("Forget my history").
/// Moves `forgets` forward inside the write so an in-flight `discover.mixes`
/// build cannot write stale time mixes back after the forget.
pub async fn forget(db: &Db, forgets: &ForgetCounts, user_id: &str) -> Result<usize, DbError> {
    let (forgets, user) = (forgets.clone(), user_id.to_owned());
    db.write(Lane::Foreground, "discover.clock.forget", move |tx| {
        forgets.bump(&user);
        Ok::<_, DbError>(tx.execute(sql::TIME_MIXES_DELETE.text(), [&user])?)
    })
    .await
}
