//! Covering-index SQL statement for private per-user skip learning.
//!
//! Reads `media_playback_events` strictly through `idx_media_playback_events_user_skip`
//! (`WHERE user_id = ?1 AND ended_at >= ?2 AND local_track_id IS NOT NULL ORDER BY ended_at ASC`).
//! Playback events never count as plays, scrobbles, or listening statistics.

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_media::playback::events::{PlayClient, PlayEnd};

droppedneedle_kernel::sql! {
    /// Person `?1`'s library playback events since `?2` (Unix ms), ordered
    /// chronologically so decay and finish recovery apply in playback order.
    /// Covered by `idx_media_playback_events_user_skip` with zero heap seeks.
    pub(super) USER_SKIP_EVENTS = "SELECT local_track_id, ended_at, ended_by, client, \
         listened_ms, duration_ms \
         FROM media_playback_events \
         WHERE user_id = ?1 AND ended_at >= ?2 AND local_track_id IS NOT NULL \
         ORDER BY ended_at ASC";
    pub(super) row SkipEventRow for [USER_SKIP_EVENTS] {
        local_track_id: String,
        ended_at: Millis,
        ended_by: PlayEnd,
        client: PlayClient,
        listened_ms: i64,
        duration_ms: Option<i64>,
    }
}
