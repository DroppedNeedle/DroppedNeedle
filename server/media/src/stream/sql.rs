//! The local file catalog's statements.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_library::corrections::continuation::CURRENT_TRACK;
use droppedneedle_library::{copy_of_group, current_track, named_group_guess};

droppedneedle_kernel::sql! {
    /// The track columns a `CatalogFile` is read from, in its mapper's order.
    fragment TRACK_FILES = "SELECT id, root_id, relative_path, file_path, title, disc_number, \
         track_number, file_format, bit_rate, duration_seconds FROM local_tracks";
    /// Albums by their MusicBrainz identity.
    fragment ALBUM_IDENTITIES = "SELECT b.id FROM local_album_external_identities e \
         JOIN local_albums b ON b.id = e.local_album_id";
    /// Only a live album with a streamable track, the oldest first.
    fragment LIVE_OLDEST = " AND b.retired_into_album_id IS NULL \
         AND EXISTS (SELECT 1 FROM local_tracks t WHERE t.local_album_id = b.id \
         AND t.availability = 'indexed') \
         ORDER BY b.created_at, b.id LIMIT 1";
    /// One streamable track's file; an id that continued into another
    /// track answers with that track.
    pub(super) TRACK_FILE = TRACK_FILES
        + " WHERE id = (" + CURRENT_TRACK + ") AND availability = 'indexed'";
    /// One album, or the album it merged into, with its artist's name.
    pub(super) ALBUM = "SELECT a.id, a.title, \
         COALESCE(an.display_name, a.album_artist_name, '') \
         FROM local_albums a LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         WHERE a.id = (SELECT COALESCE(retired_into_album_id, id) FROM local_albums \
         WHERE id = ?1)";
    /// One album's streamable files in disc and track order.
    pub(super) ALBUM_FILES = TRACK_FILES
        + " WHERE local_album_id = ?1 AND availability = 'indexed' \
         ORDER BY disc_number, track_number, id";
    /// The album a lowered release group id opens, as the pages do, when it
    /// has a streamable track.
    pub(super) ALBUM_BY_RELEASE_GROUP = "SELECT b.id FROM local_albums b WHERE b.id = ("
        + (copy_of_group!("= ?1")) + ") AND b.has_indexed_track = 1";
    /// The album a lowered release id names, never through a guess the
    /// files' tags contradict.
    pub(super) ALBUM_BY_RELEASE = ALBUM_IDENTITIES
        + " WHERE lower(e.release_mbid) = ?1 AND NOT " + (named_group_guess!("b.id"))
        + LIVE_OLDEST;
    /// The stream keys among `?2` (a JSON list) that person `?1`, whose
    /// library is restricted, may play at `?3` (ms). A key that continued
    /// into another track is judged as that track. One of three, each an
    /// indexed probe:
    /// 1. the track's album is `added` in their own library;
    /// 2. it is in a playlist someone else owns that they may read (public
    ///    or shared with them), and that owner may play it: the owner is
    ///    not restricted, or the album is `added` in theirs;
    /// 3. it is placed in the queue of the live Jam they are in.
    pub(super) MAY_PLAY = "SELECT j.value FROM json_each(?2) j CROSS JOIN local_tracks t \
         ON t.id = (" + (current_track!("j.value")) + ") \
         WHERE EXISTS (SELECT 1 FROM library_user_albums m WHERE m.user_id = ?1 \
         AND m.local_album_id = t.local_album_id AND m.state = 'added') \
         OR EXISTS (SELECT 1 FROM catalog_playlist_tracks e \
         JOIN catalog_playlists p ON p.id = e.playlist_id \
         JOIN auth_users o ON o.id = p.user_id \
         WHERE e.library_file_id = t.id AND p.user_id <> ?1 \
         AND (p.is_public <> 0 OR EXISTS (SELECT 1 FROM catalog_playlist_members pm \
         WHERE pm.playlist_id = p.id AND pm.user_id = ?1)) \
         AND (NOT (o.library_mode = 'own' AND o.adds_need_approval = 1 AND o.role = 'user') \
         OR EXISTS (SELECT 1 \
         FROM library_user_albums om WHERE om.user_id = o.id \
         AND om.local_album_id = t.local_album_id AND om.state = 'added'))) \
         OR EXISTS (SELECT 1 FROM catalog_jam_people jp \
         JOIN catalog_jams jj ON jj.id = jp.jam_id AND jj.expires_at > ?3 \
         JOIN catalog_jam_songs s ON s.jam_id = jj.id AND s.place IS NOT NULL \
         WHERE jp.user_id = ?1 AND jp.state = 'joined' \
         AND (" + (current_track!("s.track_id")) + ") = t.id)";
}
