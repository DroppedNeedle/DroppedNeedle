//! Static `sql!` statements for the strictly private Listening Clock and
//! Time-of-Day mixes (`catalog_time_mixes`, `catalog_time_mix_tracks`).
//!
//! Live library-view filtering and track hydration (`album_id`, `file_format`,
//! `duration_seconds`, `availability = 'indexed'`, `retired_into_album_id IS NULL`)
//! reuse `discover::mixes::store::tracks_by_id` / `tracks_by_id_in_view` so
//! there is one canonical view-scoped track-hydration statement.

use droppedneedle_kernel::db::time::Millis;

use crate::discover::models::{TimeMixTrackKind, TimeSlot};

droppedneedle_kernel::sql! {
    /// Person `?1`'s library plays since `?2` (Unix ms), covered by
    /// `idx_play_history_user_played_track` with zero heap seeks.
    pub(super) USER_PLAYS_365 = "SELECT local_track_id, played_at \
         FROM library_play_history INDEXED BY idx_play_history_user_played_track \
         WHERE user_id = ?1 AND played_at >= ?2 AND local_track_id IS NOT NULL";
    pub(super) row ClockPlayRow for [USER_PLAYS_365] {
        local_track_id: String,
        played_at: Millis,
    }
    /// Person `?1`'s stored IANA timezone preference, if any.
    pub(super) USER_TIMEZONE = "SELECT timezone FROM user_listening_prefs WHERE user_id = ?1";
    /// Delete every stored Time-of-Day mix of person `?1`
    /// (`catalog_time_mix_tracks` cascades on delete).
    pub(super) TIME_MIXES_DELETE = "DELETE FROM catalog_time_mixes WHERE user_id = ?1";
    /// Insert one built Time-of-Day mix row.
    pub(super) TIME_MIX_INSERT = "INSERT INTO catalog_time_mixes \
         (id, user_id, slot, day, timezone, built_at, name, top_tags, track_count) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    /// Insert one track of a built Time-of-Day mix row.
    pub(super) TIME_MIX_TRACK_INSERT = "INSERT INTO catalog_time_mix_tracks \
         (mix_id, position, kind, local_track_id, title, artist_name, artist_mbid, \
          album_title, release_group_mbid) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    /// Person `?1`'s kept Time-of-Day mixes in circadian order.
    pub(super) TIME_MIXES_KEPT = "SELECT id, slot, day, timezone, built_at, name, \
         top_tags, track_count \
         FROM catalog_time_mixes WHERE user_id = ?1 \
         ORDER BY CASE slot \
             WHEN 'morning' THEN 0 \
             WHEN 'afternoon' THEN 1 \
             WHEN 'evening' THEN 2 \
             ELSE 3 \
         END";
    pub(super) row KeptTimeMixRow for [TIME_MIXES_KEPT] {
        id: String,
        slot: TimeSlot,
        day: String,
        timezone: String,
        built_at: Millis,
        name: String,
        top_tags: String,
        track_count: i64,
    }
    /// Person `?1`'s stored Time-of-Day mix tracks in mix and position order
    /// (hydrated and view-filtered through `mixes::store::tracks_by_id*`).
    pub(super) TIME_MIX_TRACKS_STORED = "SELECT k.mix_id AS mix_id, k.kind AS kind, \
         k.local_track_id AS local_track_id, k.title AS title, \
         k.artist_name AS artist_name, k.artist_mbid AS artist_mbid, \
         k.album_title AS album_title, k.release_group_mbid AS release_group_mbid \
         FROM catalog_time_mixes x \
         CROSS JOIN catalog_time_mix_tracks k ON k.mix_id = x.id \
         WHERE x.user_id = ?1 \
         ORDER BY x.id, k.position";
    pub(super) row StoredTimeMixTrackRow for [TIME_MIX_TRACKS_STORED] {
        mix_id: String,
        kind: TimeMixTrackKind,
        local_track_id: String,
        title: String,
        artist_name: String,
        artist_mbid: Option<String>,
        album_title: Option<String>,
        release_group_mbid: Option<String>,
    }
}
