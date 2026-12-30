//! The local file catalog's statements.

use droppedneedle_library::corrections::continuation::CURRENT_TRACK;
use droppedneedle_library::{copy_of_group, named_group_guess, restricted_account};

/// Playback rule arm 3 for track `$track` on album `$album`: it is in a
/// playlist someone other than `?1` owns that `?1` may read (public or
/// shared with them, as collections' `READABLE` reads it; the two change
/// together), and that owner may play it: they are not restricted, or the
/// song is `added` in their library: its album is, and they have no mark
/// against the song itself.
macro_rules! in_others_playlist {
    ($track:literal, $album:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM catalog_playlist_tracks e \
             JOIN catalog_playlists p ON p.id = e.playlist_id \
             JOIN auth_users o ON o.id = p.user_id \
             WHERE e.library_file_id = ",
            $track,
            " AND p.user_id <> ?1 \
             AND (p.is_public <> 0 OR EXISTS (SELECT 1 FROM catalog_playlist_members pm \
             WHERE pm.playlist_id = p.id AND pm.user_id = ?1)) \
             AND (NOT ",
            restricted_account!("o"),
            " OR (EXISTS (SELECT 1 FROM library_user_albums om WHERE om.user_id = o.id \
             AND om.local_album_id = ",
            $album,
            " AND om.state = 'added') AND NOT EXISTS (SELECT 1 FROM library_user_track_marks ok \
             WHERE ok.user_id = o.id AND ok.local_track_id = ",
            $track,
            "))))"
        )
    };
}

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
    /// One track's file columns plus `local_album_id` and `availability` by
    /// primary key, so a restricted open resolves and gates in one read.
    pub(super) TRACK_FILE_BY_ID = "SELECT id, root_id, relative_path, file_path, title, \
         disc_number, track_number, file_format, bit_rate, duration_seconds, \
         local_album_id, availability FROM local_tracks WHERE id = ?1";
    /// One indexed track's file columns plus `local_album_id` by `(root_id,
    /// relative_path)` (`sqlite_autoindex_local_tracks_2`), so a restricted
    /// plugin file stream resolves and gates in one indexed seek.
    pub(super) TRACK_FILE_BY_PATH = "SELECT id, root_id, relative_path, file_path, title, \
         disc_number, track_number, file_format, bit_rate, duration_seconds, \
         local_album_id FROM local_tracks \
         WHERE root_id = ?1 AND relative_path = ?2 AND availability = 'indexed'";
    /// The streamable target file of a continued track id `?1`, with its
    /// `local_album_id`.
    pub(super) TRACK_ALIAS_FILE = "SELECT t.id, t.root_id, t.relative_path, t.file_path, \
         t.title, t.disc_number, t.track_number, t.file_format, t.bit_rate, \
         t.duration_seconds, t.local_album_id FROM local_track_aliases x \
         JOIN local_tracks t ON t.id = x.local_track_id \
         WHERE x.alias = ?1 AND t.availability = 'indexed'";
    /// Covering lookup of one track's id, album and availability for the
    /// playback rule (`idx_local_tracks_id_availability_album`).
    pub(super) TRACK_PLAY_INFO = "SELECT id, local_album_id, availability \
         FROM local_tracks WHERE id = ?1";
    /// Covering lookup of the continuation target of a non-indexed track id.
    pub(super) TRACK_ALIAS_PLAY_INFO = "SELECT t.id, t.local_album_id, t.availability \
         FROM local_track_aliases x JOIN local_tracks t ON t.id = x.local_track_id \
         WHERE x.alias = ?1";
    /// Playback rule arm 1: track `?3` on album `?2` is `added` in person
    /// `?1`'s library.
    pub(super) MAY_PLAY_OWN_SONG = "SELECT 1 FROM library_user_albums \
         WHERE user_id = ?1 AND local_album_id = ?2 AND state = 'added' \
         AND NOT EXISTS (SELECT 1 FROM library_user_track_marks k \
         WHERE k.user_id = ?1 AND k.local_track_id = ?3)";
    /// Playback rule arm 2a: the live Jam person `?1` is currently joined to
    /// at `?2` (ms), if any (`idx_catalog_jam_people_one_jam`).
    pub(super) USER_LIVE_JAM = "SELECT jp.jam_id FROM catalog_jam_people jp \
         JOIN catalog_jams jj ON jj.id = jp.jam_id \
         WHERE jp.user_id = ?1 AND jp.state = 'joined' AND jj.expires_at > ?2";
    /// Playback rule arm 2b: whether Jam `?1` has resolved track `?2`
    /// (`?3` = 1 when `?2` is indexed) placed in its queue, matching either
    /// `?2` directly or an unindexed alias that continued into `?2`.
    pub(super) JAM_HAS_TRACK = "SELECT 1 FROM catalog_jam_songs s \
         WHERE s.jam_id = ?1 AND s.place IS NOT NULL \
         AND ((s.track_id = ?2 AND (?3 = 1 \
              OR NOT EXISTS (SELECT 1 FROM local_track_aliases sx WHERE sx.alias = s.track_id))) \
              OR (s.track_id <> ?2 AND EXISTS (SELECT 1 FROM local_track_aliases sx \
                  JOIN local_tracks st ON st.id = sx.alias \
                  WHERE sx.local_track_id = ?2 AND sx.alias = s.track_id \
                  AND st.availability <> 'indexed'))) \
         LIMIT 1";
    /// Fast covering check whether track `?1` appears in any playlist at all
    /// (`idx_catalog_playlist_tracks_library_file`).
    pub(super) TRACK_IN_ANY_PLAYLIST = "SELECT 1 FROM catalog_playlist_tracks \
         WHERE library_file_id = ?1 LIMIT 1";
    /// Playback rule arm 3: track `?2` (on album `?3`) is in a playlist
    /// owned by someone other than `?1` that `?1` may read, and that owner
    /// may play it.
    pub(super) MAY_PLAY_PLAYLIST = "SELECT 1 WHERE " + (in_others_playlist!("?2", "?3"));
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
    /// into another track is judged as that track without building a temp
    /// B-tree: `local_track_aliases.alias` references `local_tracks(id)`, so
    /// an indexed track skips the alias table completely. One of three, each
    /// an indexed probe:
    /// 1. the song is `added` in their own library;
    /// 2. it is placed in the queue of the live Jam they are in;
    /// 3. it is in a playlist someone else owns that they may read (public
    ///    or shared with them), and that owner may play it: the owner is
    ///    not restricted, or the song is `added` in theirs.
    pub(super) MAY_PLAY = "SELECT j.value FROM json_each(?2) j \
         CROSS JOIN local_tracks orig ON orig.id = j.value \
         LEFT JOIN local_track_aliases x \
           ON orig.availability <> 'indexed' AND x.alias = orig.id \
         LEFT JOIN local_tracks dest ON dest.id = x.local_track_id \
         WHERE EXISTS (SELECT 1 FROM library_user_albums m WHERE m.user_id = ?1 \
         AND m.local_album_id = COALESCE(dest.local_album_id, orig.local_album_id) \
         AND m.state = 'added') AND NOT EXISTS (SELECT 1 FROM library_user_track_marks k \
         WHERE k.user_id = ?1 AND k.local_track_id = COALESCE(dest.id, orig.id)) \
         OR EXISTS (SELECT 1 FROM catalog_jam_people jp \
         JOIN catalog_jams jj ON jj.id = jp.jam_id AND jj.expires_at > ?3 \
         JOIN catalog_jam_songs s ON s.jam_id = jj.id AND s.place IS NOT NULL \
         WHERE jp.user_id = ?1 AND jp.state = 'joined' \
         AND ((s.track_id = COALESCE(dest.id, orig.id) \
               AND (COALESCE(dest.availability, orig.availability) = 'indexed' \
                    OR NOT EXISTS (SELECT 1 FROM local_track_aliases sx \
                                   WHERE sx.alias = s.track_id))) \
              OR (s.track_id <> COALESCE(dest.id, orig.id) \
                  AND EXISTS (SELECT 1 FROM local_track_aliases sx \
                              JOIN local_tracks st ON st.id = sx.alias \
                              WHERE sx.local_track_id = COALESCE(dest.id, orig.id) \
                                AND sx.alias = s.track_id \
                                AND st.availability <> 'indexed')))) \
         OR " + (in_others_playlist!(
            "COALESCE(dest.id, orig.id)",
            "COALESCE(dest.local_album_id, orig.local_album_id)"
        ));
}
