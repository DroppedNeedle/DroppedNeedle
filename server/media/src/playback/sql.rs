//! The playback store's statements.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_library::corrections::continuation::CURRENT_TRACK;
use droppedneedle_library::recording_mbid;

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
         navidrome_handles_external_scrobbles, primary_music_source, \
         now_playing_visibility, auto_request_personal_mix \
         FROM user_listening_prefs WHERE user_id = ?1";
    /// Store one user's whole preferences row.
    pub(super) SAVE_PREFS = "INSERT INTO user_listening_prefs \
         (user_id, scrobble_to_lastfm, scrobble_to_listenbrainz, \
          navidrome_handles_external_scrobbles, primary_music_source, \
          now_playing_visibility, updated_at, auto_request_personal_mix) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT (user_id) DO UPDATE SET \
          scrobble_to_lastfm = excluded.scrobble_to_lastfm, \
          scrobble_to_listenbrainz = excluded.scrobble_to_listenbrainz, \
          navidrome_handles_external_scrobbles = excluded.navidrome_handles_external_scrobbles, \
          primary_music_source = excluded.primary_music_source, \
          now_playing_visibility = excluded.now_playing_visibility, \
          updated_at = excluded.updated_at, \
          auto_request_personal_mix = excluded.auto_request_personal_mix";
    /// The stored document of one user's link to one service, and whether
    /// the link is enabled.
    pub(super) CONNECTION = "SELECT connection_data, enabled FROM user_connections \
         WHERE user_id = ?1 AND service = ?2";
    /// One user's display name and username.
    pub(super) DISPLAY_NAMES = "SELECT display_name, username FROM auth_users WHERE id = ?1";
    /// Record how one playback ended.
    pub(super) RECORD_EVENT = "INSERT INTO media_playback_events \
         (id, user_id, local_track_id, recording_mbid, release_group_mbid, track_name, \
          artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
          ended_by, came_from, came_from_id, counted) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)";
    /// Every playback event of one user.
    pub(super) FORGET_EVENTS = "DELETE FROM media_playback_events WHERE user_id = ?1";
    /// Up to 500 playback events that ended before `?1` (unix ms).
    pub(super) PRUNE_OLD_EVENTS_CHUNK = "DELETE FROM media_playback_events \
         WHERE id IN (SELECT id FROM media_playback_events WHERE ended_at < ?1 LIMIT 500)";
}
