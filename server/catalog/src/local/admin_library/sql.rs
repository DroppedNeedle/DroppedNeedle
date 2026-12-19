//! Statements of an admin's library changes: the albums an own library
//! starts with, each account's place for one album, and where an admin's
//! add left each album.

// `sql!` joins one token per part, so a part built by a macro is written
// in parentheses.
#![allow(unused_parens)]

use droppedneedle_library::{account_sees_row, owned_album, owns_group, restricted_account};

use crate::collections::sql::{made_by_app, synced_song};
use crate::local::models::LibraryPlace;

droppedneedle_kernel::sql! {
    /// The albums account `?1`'s own library starts with when it leaves the
    /// whole library, each with whether an approval covers it: every owned
    /// copy of an album or song request of theirs that landed (approved
    /// when it was dispatched), and the albums of songs in their own (not
    /// app-made) playlists (approved for a song an approved sync took).
    /// Read before the switch's write, which keeps only those the server
    /// still holds.
    pub(super) SEED_ALBUMS = "WITH asked AS (SELECT lower(CASE h.request_kind \
             WHEN 'track' THEN h.track_release_group_mbid ELSE h.musicbrainz_id END) AS grp, \
             MAX(h.dispatch_authorized) AS approval \
             FROM request_history_requesters r JOIN request_history h \
             ON h.musicbrainz_id_lower = r.musicbrainz_id_lower \
             WHERE r.user_id = ?1 AND h.status IN ('imported', 'incomplete') GROUP BY 1) \
         SELECT album_id, MAX(approval) AS approval FROM (SELECT o.album_id, q.approval FROM ("
        + (owns_group!("IN (SELECT grp FROM asked)"))
        + ") o JOIN asked q ON q.grp = o.group_mbid \
         UNION ALL SELECT t.local_album_id, " + (synced_song!("p.id", "e")) + " \
         FROM catalog_playlists p \
         JOIN catalog_playlist_tracks e ON e.playlist_id = p.id \
         JOIN local_tracks t ON t.id = e.library_file_id \
         WHERE p.user_id = ?1 AND NOT " + (made_by_app!("p")) + ") GROUP BY album_id";
    pub(super) row SeedAlbum for [SEED_ALBUMS] {
        album_id: String,
        approval: bool,
    }
    /// Every account with where album `?1` stands in its library, by
    /// display name: nowhere when the server holds no music of it; else
    /// a whole library holds it unless it removed it, and an own one when
    /// it added it, or asked while its asks read as its own.
    pub(crate) ALBUM_PEOPLE = "SELECT u.id AS user_id, u.display_name, u.library_mode, \
         CASE WHEN NOT EXISTS (SELECT 1 FROM local_albums a WHERE a.id = ?1 AND "
        + (owned_album!("a"))
        + ") THEN 'not_held' \
         WHEN " + (account_sees_row!("u", "m")) + " THEN 'yours' \
         WHEN m.state = 'asked' AND " + (restricted_account!("u")) + " THEN 'waiting' \
         ELSE 'on_server' END AS place \
         FROM auth_users u LEFT JOIN library_user_albums m \
         ON m.user_id = u.id AND m.local_album_id = ?1 \
         ORDER BY u.display_name COLLATE NOCASE, u.id";
    pub(super) row AlbumPersonRow for [ALBUM_PEOPLE] {
        user_id: String,
        display_name: String,
        library_mode: droppedneedle_auth::LibraryMode,
        place: LibraryPlace,
    }
    /// The accounts of `?1` (a JSON list) that exist.
    pub(crate) EXISTING_ACCOUNTS = "SELECT u.id FROM json_each(?1) j \
         JOIN auth_users u ON u.id = j.value";
    /// The albums of `?1` (a JSON list of album ids) the server holds music
    /// of.
    pub(crate) HELD_ALBUM_IDS = "SELECT a.id FROM json_each(?1) j \
         JOIN local_albums a ON a.id = j.value WHERE " + (owned_album!("a"));
}
