//! The playback store's statements.

use droppedneedle_auth::listed_user;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::corrections::continuation::CURRENT_TRACK;
use droppedneedle_library::recording_mbid;

use super::forwarding::Service;

droppedneedle_kernel::sql! {
    /// The track a local id names now, with its recording and the release
    /// group its album was matched to. The recording is its match row's,
    /// else the file's own. Identification writes a track's row only where
    /// that track's own evidence supports it, so a scrobble sends it even
    /// when the album's edition is a guess.
    pub(super) TRACK = "SELECT t.id AS id, t.local_album_id AS local_album_id, t.title AS title, \
         t.artist_name AS artist_name, t.album_title AS album_title, \
         t.duration_seconds AS duration_seconds, "
         + (recording_mbid!("i", "t"))
         + " AS recording_mbid, \
         (SELECT e.release_group_mbid FROM local_album_external_identities e \
          WHERE e.local_album_id = t.local_album_id) AS rg_mbid \
         FROM local_tracks t LEFT JOIN local_track_external_identities i \
         ON i.local_track_id = t.id AND i.provider = 'musicbrainz' \
         WHERE t.id = (" + CURRENT_TRACK + ")";
    /// The track a local id names now, so a play is filed under the track
    /// an id continued or merged into by the time it is written.
    pub(super) CURRENT_TRACK_ID = "SELECT (" + CURRENT_TRACK + ")";
    /// Record one play, filed under the track, its album and its first
    /// credited artist when the track is known.
    pub(super) RECORD_PLAY = "INSERT INTO library_play_history \
         (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, \
          artist_name, album_name, recording_mbid, release_group_mbid, duration_ms, \
          source, played_at) \
         SELECT ?1, ?2, t.id, t.local_album_id, \
          COALESCE((SELECT x.local_artist_id FROM local_track_artists x \
                    WHERE x.local_track_id = t.id ORDER BY x.position LIMIT 1), \
                   a.album_artist_id), \
          ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11 \
         FROM (SELECT 1) \
         LEFT JOIN local_tracks t ON t.id = ?3 \
         LEFT JOIN local_albums a ON a.id = t.local_album_id";
    /// One play as a scrobble of it is sent.
    pub(super) PLAY = "SELECT user_id, track_name, artist_name, album_name, recording_mbid, \
         duration_ms, played_at FROM library_play_history WHERE id = ?1";
    /// One user's listening preferences.
    pub(super) PREFS = "SELECT scrobble_to_lastfm, scrobble_to_listenbrainz, \
         navidrome_handles_external_scrobbles, \
         now_playing_visibility, auto_request_personal_mix, \
         year_review_include_listens, timezone \
         FROM user_listening_prefs WHERE user_id = ?1";
    /// Store one user's whole preferences row.
    pub(super) SAVE_PREFS = "INSERT INTO user_listening_prefs \
         (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
          navidrome_handles_external_scrobbles, \
          now_playing_visibility, updated_at, auto_request_personal_mix, \
          year_review_include_listens, timezone) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT (user_id) DO UPDATE SET \
          scrobble_to_lastfm = excluded.scrobble_to_lastfm, \
          scrobble_to_listenbrainz = excluded.scrobble_to_listenbrainz, \
          navidrome_handles_external_scrobbles = excluded.navidrome_handles_external_scrobbles, \
          now_playing_visibility = excluded.now_playing_visibility, \
          updated_at = excluded.updated_at, \
          auto_request_personal_mix = excluded.auto_request_personal_mix, \
          year_review_include_listens = excluded.year_review_include_listens, \
          timezone = excluded.timezone";
    /// The stored document of one user's link to one service, and whether
    /// the link is enabled.
    pub(super) CONNECTION = "SELECT connection_data, enabled FROM user_connections \
         WHERE user_id = ?1 AND service = ?2";
    /// One user's chosen display name; NULL when they have not chosen one.
    /// Never falls back to an unchosen default or login username.
    pub(super) DISPLAY_NAMES = "SELECT CASE WHEN " + (listed_user!("u")) + " THEN u.display_name END \
         FROM auth_users u WHERE u.id = ?1";
    /// One user's chosen display name and login username, for compat
    /// `getNowPlaying` where Subsonic requires a non-empty `username`.
    pub(super) COMPAT_USER_NAME = "SELECT CASE WHEN " + (listed_user!("u"))
        + " THEN u.display_name END AS display_name, u.username AS username \
         FROM auth_users u WHERE u.id = ?1";
    /// Chosen display name and login username of one account.
    pub(super) row CompatUserNameRow for [COMPAT_USER_NAME] {
        display_name: Option<String>,
        username: Option<String>,
    }
    /// Record how one playback ended.
    pub(super) RECORD_EVENT = "INSERT INTO media_playback_events \
         (id, user_id, local_track_id, recording_mbid, release_group_mbid, track_name, \
          artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
          ended_by, came_from, came_from_id, counted) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)";
    /// Up to 500 playback events of one user, seeking the covering user index
    /// and deleting by integer rowid.
    pub(super) FORGET_EVENTS_CHUNK = "DELETE FROM media_playback_events \
         WHERE rowid IN ( \
           SELECT rowid FROM media_playback_events WHERE user_id = ?1 LIMIT 500 \
         )";
    /// Up to 500 playback events that ended before `?1` (unix ms).
    pub(super) PRUNE_OLD_EVENTS_CHUNK = "DELETE FROM media_playback_events \
         WHERE id IN (SELECT id FROM media_playback_events WHERE ended_at < ?1 LIMIT 500)";
    /// Retarget playback events from continued track `?1` to `?2`.
    pub(super) RETARGET_EVENT_TRACK = "UPDATE media_playback_events \
         SET local_track_id = ?2 WHERE local_track_id = ?1";
    /// Detach playback events for forgotten track ids (`?1`, JSON array),
    /// preserving the event rows.
    pub(super) DETACH_EVENT_TRACKS = "UPDATE media_playback_events \
         SET local_track_id = NULL \
         WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    /// Record a delivered scrobble and clear any stored delivery error.
    pub(super) RECORD_SCROBBLE_SUCCESS = "INSERT INTO media_scrobble_status \
         (user_id, service, last_scrobbled_at, last_error_code, last_error_at, updated_at) \
         VALUES (?1, ?2, ?3, NULL, NULL, ?3) \
         ON CONFLICT (user_id, service) DO UPDATE SET \
          last_scrobbled_at = excluded.last_scrobbled_at, \
          last_error_code = NULL, \
          last_error_at = NULL, \
          updated_at = excluded.updated_at";
    /// Record a service-level scrobble delivery error, keeping any prior
    /// `last_scrobbled_at`.
    pub(super) RECORD_SCROBBLE_ERROR = "INSERT INTO media_scrobble_status \
         (user_id, service, last_scrobbled_at, last_error_code, last_error_at, updated_at) \
         VALUES (?1, ?2, NULL, ?3, ?4, ?4) \
         ON CONFLICT (user_id, service) DO UPDATE SET \
          last_error_code = excluded.last_error_code, \
          last_error_at = excluded.last_error_at, \
          updated_at = excluded.updated_at";
    /// Clear a stored scrobble error when the user reconnects a service.
    pub(super) CLEAR_SCROBBLE_ERROR = "UPDATE media_scrobble_status \
         SET last_error_code = NULL, last_error_at = NULL, updated_at = ?3 \
         WHERE user_id = ?1 AND service = ?2";
    /// Drop a user's stored scrobble health row for one service on disconnect.
    pub(super) DELETE_SCROBBLE_STATUS = "DELETE FROM media_scrobble_status \
         WHERE user_id = ?1 AND service = ?2";
    /// One user's stored scrobble delivery health rows.
    pub(super) SCROBBLE_STATUS_ROWS = "SELECT service, last_scrobbled_at, \
         last_error_code, last_error_at \
         FROM media_scrobble_status WHERE user_id = ?1";
    /// One stored scrobble delivery health row.
    pub(super) row ScrobbleStatusRow for [SCROBBLE_STATUS_ROWS] {
        service: Service,
        last_scrobbled_at: Option<Millis>,
        last_error_code: Option<String>,
        last_error_at: Option<Millis>,
    }
    /// Live queued or running scrobble jobs for one user, grouped by job kind.
    pub(super) SCROBBLE_WAITING_COUNTS = "SELECT j.kind AS kind, COUNT(*) AS waiting \
         FROM durable_jobs j \
         JOIN library_play_history p ON p.id = j.idempotency_key \
         WHERE j.state IN ('queued', 'running') \
           AND j.kind IN ('scrobble.lastfm', 'scrobble.listenbrainz') \
           AND p.user_id = ?1 \
         GROUP BY j.kind";
    /// Count of waiting scrobble jobs for one service kind.
    pub(super) row WaitingCountRow for [SCROBBLE_WAITING_COUNTS] {
        kind: String,
        waiting: i64,
    }
    /// One user's Last.fm and ListenBrainz connection rows with link timestamps.
    pub(super) CONNECTION_META = "SELECT service, connection_data, enabled, \
         created_at, updated_at \
         FROM user_connections \
         WHERE user_id = ?1 AND service IN ('lastfm', 'listenbrainz')";
    /// One scrobble service connection row with its timestamps.
    pub(super) row ConnectionMetaRow for [CONNECTION_META] {
        service: Service,
        connection_data: String,
        enabled: bool,
        created_at: Millis,
        updated_at: Millis,
    }
}
