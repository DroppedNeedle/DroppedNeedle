//! Statements of an admin's library changes: the albums an own library
//! starts with, each account's place for one album, and where an admin's
//! add left each album.

use droppedneedle_library::{account_sees_row, owned_album, owns_group, restricted_account};

use crate::collections::sql::{made_by_app, synced_song};
use crate::local::models::LibraryPlace;

droppedneedle_kernel::sql! {
    /// The albums account `?1`'s own library starts with when it leaves the
    /// whole library, each with whether an approval covers it: every owned
    /// copy of an album request of theirs that landed (approved when it was
    /// dispatched). Read before the switch's write, which keeps only those
    /// the server still holds.
    pub SEED_ALBUMS = "WITH asked AS (SELECT lower(h.musicbrainz_id) AS grp, \
             MAX(h.dispatch_authorized) AS approval \
             FROM request_history_requesters r JOIN request_history h \
             ON h.musicbrainz_id_lower = r.musicbrainz_id_lower \
             WHERE r.user_id = ?1 AND h.request_kind = 'album' \
             AND h.status IN ('imported', 'incomplete') GROUP BY 1) \
         SELECT o.album_id AS id, MAX(q.approval) AS approval FROM ("
        + (owns_group!("IN (SELECT grp FROM asked)"))
        + ") o JOIN asked q ON q.grp = o.group_mbid GROUP BY o.album_id";
    /// The single songs it starts with: what their song requests brought, and
    /// those in their own (not app-made) playlists (approved for a song an
    /// approved sync took), grouped with each song's album and total
    /// `local_tracks` count (matching `MARK_OTHERS`) so switch seeding bounds
    /// written track-mark rows per turn.
    pub SEED_SONGS = "WITH asked AS (SELECT lower(h.musicbrainz_id) AS recording, \
             MAX(h.dispatch_authorized) AS approval \
             FROM request_history_requesters r JOIN request_history h \
             ON h.musicbrainz_id_lower = r.musicbrainz_id_lower \
             WHERE r.user_id = ?1 AND h.request_kind = 'track' \
             AND h.status IN ('imported', 'incomplete') GROUP BY 1) \
         SELECT s.id, MAX(s.approval) AS approval, st.local_album_id AS album_id, \
           (SELECT COUNT(*) FROM local_tracks lt \
            WHERE lt.local_album_id = st.local_album_id) AS album_tracks \
         FROM (SELECT i.local_track_id AS id, q.approval \
         FROM asked q JOIN local_track_external_identities i \
         ON lower(i.recording_mbid) = q.recording AND i.provider = 'musicbrainz' \
         UNION ALL SELECT t.id, " + (synced_song!("p.id", "e")) + " \
         FROM catalog_playlists p \
         JOIN catalog_playlist_tracks e ON e.playlist_id = p.id \
         JOIN local_tracks t ON t.id = e.library_file_id \
         WHERE p.user_id = ?1 AND NOT " + (made_by_app!("p")) + ") s \
         JOIN local_tracks st ON st.id = s.id \
         GROUP BY s.id, st.local_album_id \
         ORDER BY st.local_album_id, approval DESC, s.id";
    pub row Seed for [SEED_ALBUMS] {
        id: String,
        approval: bool,
    }
    pub row SeedSong for [SEED_SONGS] {
        id: String,
        approval: bool,
        album_id: String,
        album_tracks: i64,
    }
    /// Every account with where album `?1` stands in its library, by
    /// display name: nowhere when the server holds no music of it; else
    /// a whole library holds it unless it removed it, and an own one when
    /// it added it, or asked while its asks read as its own.
    pub ALBUM_PEOPLE = "SELECT u.id AS user_id, u.display_name, u.library_mode, \
         CASE WHEN NOT EXISTS (SELECT 1 FROM local_albums a WHERE a.id = ?1 AND "
        + (owned_album!("a"))
        + ") THEN 'not_held' \
         WHEN " + (account_sees_row!("u", "m")) + " THEN 'yours' \
         WHEN m.state = 'asked' AND " + (restricted_account!("u")) + " THEN 'waiting' \
         ELSE 'on_server' END AS place \
         FROM auth_users u LEFT JOIN library_user_albums m \
         ON m.user_id = u.id AND m.local_album_id = ?1 \
         ORDER BY u.display_name COLLATE NOCASE, u.id";
    pub row AlbumPersonRow for [ALBUM_PEOPLE] {
        user_id: String,
        display_name: String,
        library_mode: droppedneedle_auth::LibraryMode,
        place: LibraryPlace,
    }
    /// The accounts of `?1` (a JSON list) that exist.
    pub EXISTING_ACCOUNTS = "SELECT u.id FROM json_each(?1) j \
         JOIN auth_users u ON u.id = j.value";
    /// The albums of `?1` (a JSON list of album ids) the server holds music
    /// of.
    pub HELD_ALBUM_IDS = "SELECT a.id FROM json_each(?1) j \
         JOIN local_albums a ON a.id = j.value WHERE " + (owned_album!("a"));
}
