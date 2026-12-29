//! Unified search's local reads.

use crate::local::sql::{musicbrainz, owned_album, owned_artist, track_codec};
use droppedneedle_library::{named_group_guess, recording_mbid};

droppedneedle_kernel::sql! {
    /// One page of artist hits: live rows whose folded name contains the
    /// pattern, exact first, then prefix, then alphabetical. Binds: the
    /// contains pattern, the folded query, the prefix pattern, limit, offset.
    pub(super) ARTIST_HITS = (concat!(
        "SELECT a.id AS id, a.display_name AS display_name, a.folded_name AS folded_name, \
         e.provider_artist_id AS mbid, (SELECT NULLIF(c.disambiguation, '') \
         FROM library_identify_artist_id_checks c WHERE c.artist_mbid = lower(e.provider_artist_id) \
         AND EXISTS (SELECT 1 FROM local_artists o WHERE o.folded_name = a.folded_name \
          AND o.id <> a.id AND o.retired_into_artist_id IS NULL \
          AND o.kind <> 'various_artists')) AS disambiguation, (",
        owned_artist!("a"),
        ") AS owned FROM local_artists a \
         LEFT JOIN local_artist_external_identities e ON e.local_artist_id = a.id AND ",
        musicbrainz!("e"),
        " WHERE a.retired_into_artist_id IS NULL \
         AND a.folded_name LIKE ? ESCAPE '\\' \
         ORDER BY CASE WHEN a.folded_name = ? THEN 0 \
         WHEN a.folded_name LIKE ? ESCAPE '\\' THEN 1 ELSE 2 END, \
         a.folded_name ASC LIMIT ? OFFSET ?"
    ));
    pub(super) row ArtistHit for [ARTIST_HITS] {
        id: String,
        display_name: String,
        folded_name: String,
        mbid: Option<String>,
        disambiguation: Option<String>,
        owned: bool,
    }
    /// One album page's columns and the rows it reads. A guess its files
    /// contradict gives no group: the hit opens as the album itself.
    fragment ALBUM_START = (concat!(
        "SELECT b.id AS id, b.title AS title, b.title_folded AS title_folded, \
         b.album_artist_name AS album_artist_name, b.year AS year, \
         CASE WHEN ",
        named_group_guess!("b.id"),
        " THEN NULL ELSE e.release_group_mbid END AS mbid, \
         (w.local_album_id IS NOT NULL) AS own_art \
         FROM local_albums b \
         LEFT JOIN local_album_artwork w ON w.local_album_id = b.id \
         AND w.source IN ('folder','embedded','manual') \
         LEFT JOIN local_album_external_identities e ON e.local_album_id = b.id AND ",
        musicbrainz!("e"),
        " WHERE ",
        owned_album!("b")
    ));
    /// An album page's rank and cut: exact title first, then a title
    /// prefix, then the rest.
    fragment ALBUM_END = " ORDER BY CASE WHEN b.title_folded = ?2 THEN 0 \
        WHEN b.title_folded LIKE ?3 ESCAPE '\\' THEN 1 ELSE 2 END, \
        b.title_folded ASC LIMIT ?4 OFFSET ?5";
    /// One page of album hits: owned albums matching every word in JSON array
    /// `?1` (`%word%` LIKE patterns) in their title or album artist. Binds:
    /// `?1` JSON array of contains patterns, `?2` folded query, `?3` prefix
    /// pattern, `?4` limit, `?5` offset.
    pub(super) ALBUM_HITS = ALBUM_START
        + " AND NOT EXISTS ( \
            SELECT 1 FROM json_each(?1) w \
            WHERE NOT (b.title_folded LIKE w.value ESCAPE '\\' \
              OR COALESCE(b.album_artist_name_folded, '') LIKE w.value ESCAPE '\\') \
          )"
        + ALBUM_END;
    pub(super) row AlbumHit for [ALBUM_HITS] {
        id: String,
        title: String,
        title_folded: String,
        album_artist_name: Option<String>,
        year: Option<i32>,
        mbid: Option<String>,
        own_art: bool,
    }

    /// A song hit's columns and the page it is cut from. Binds: the folded
    /// query, the prefix pattern and the contains pattern for the tier, then
    /// those of the match that follows.
    fragment SONG_START = (concat!(
        "SELECT t.id AS id, t.title AS title, t.title_folded AS title_folded, \
         t.artist_name AS artist_name, t.year AS year, t.local_album_id AS local_album_id, \
         t.album_title AS album_title, t.disc_number AS disc_number, \
         t.track_number AS track_number, t.duration_seconds AS duration_seconds, \
         ",
        track_codec!("t"),
        " AS file_format, t.bit_depth AS bit_depth, t.bit_rate AS bit_rate, \
         t.sample_rate AS sample_rate, t.channels AS channels, ",
        recording_mbid!("e", "t"),
        " AS mbid, ae.release_group_mbid AS release_group_mbid, \
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available, \
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS own_art, \
         (SELECT ta.local_artist_id FROM local_track_artists ta \
          WHERE ta.local_track_id = t.id ORDER BY ta.position LIMIT 1) AS artist_id \
         FROM (SELECT t.rowid AS hit, \
               CASE WHEN t.title_folded = ? THEN 0 \
               WHEN t.title_folded LIKE ? ESCAPE '\\' THEN 1 \
               WHEN t.title_folded LIKE ? ESCAPE '\\' THEN 2 ELSE 3 END AS tier \
               FROM local_tracks t \
               WHERE +t.availability = 'indexed' AND "
    ));
    /// Closes the page, limit and offset bound, and joins what its rows
    /// show: the identities, the artwork and the track artist.
    fragment SONG_END = (concat!(
        " ORDER BY tier, t.title_folded, t.artist_name_folded, t.id LIMIT ? OFFSET ?) p \
         JOIN local_tracks t ON t.rowid = p.hit \
         LEFT JOIN local_track_external_identities e \
         ON e.local_track_id = t.id AND ",
        musicbrainz!("e"),
        " LEFT JOIN local_album_external_identities ae \
         ON ae.local_album_id = t.local_album_id AND ",
        musicbrainz!("ae"),
        " LEFT JOIN local_album_artwork w ON w.local_album_id = t.local_album_id \
         ORDER BY p.tier, t.title_folded, t.artist_name_folded, t.id"
    ));
    /// Song hits for a query with no word of 3+ characters: a title prefix
    /// or an exact artist name, each through its own index. The prefix walk
    /// stops after the page's last row (bound as limit plus offset), since
    /// every prefix match outranks every other match and the walk runs in
    /// rank order.
    pub(super) SONG_HITS_SHORT = SONG_START
        + "t.rowid IN (SELECT rowid FROM (SELECT rowid FROM local_tracks \
         WHERE availability = 'indexed' AND title_folded >= ? AND title_folded < ? \
         ORDER BY title_folded, artist_name_folded, id LIMIT ?) \
         UNION SELECT rowid FROM local_tracks \
         WHERE availability = 'indexed' AND COALESCE(artist_name_folded, '') = ?)"
        + SONG_END;
    /// Song hits through the FTS index (`?4`) with optional short-word LIKE
    /// patterns in JSON array `?5` (`"[]"` when none).
    pub(super) SONG_HITS_WORDS = SONG_START
        + "t.rowid IN (SELECT rowid FROM local_tracks_fts WHERE local_tracks_fts MATCH ?4) \
           AND NOT EXISTS ( \
             SELECT 1 FROM json_each(?5) sw \
             WHERE NOT ( \
               t.title_folded LIKE sw.value ESCAPE '\\' \
               OR COALESCE(t.artist_name_folded, '') LIKE sw.value ESCAPE '\\' \
               OR COALESCE(t.album_title_folded, '') LIKE sw.value ESCAPE '\\' \
             ) \
           )"
        + SONG_END;
    /// The library's copies of a JSON array of lowercase recording MBIDs (`?4`),
    /// driven explicitly from the indexed UNION via `CROSS JOIN` so SQLite
    /// never flips to a full `local_albums` scan under 100k `sqlite_stat1`.
    /// `t1.embedded_recording_mbid IS NOT NULL` stays without `+` to match
    /// partial index `idx_local_tracks_recording_lower`.
    pub(super) SONG_HITS_BY_RECORDING = SONG_START
        + (concat!(
            "t.id IN ( \
               SELECT ct.id FROM ( \
                 SELECT e1.local_track_id AS id \
                 FROM json_each(?4) q \
                 CROSS JOIN local_track_external_identities e1 \
                   ON lower(e1.recording_mbid) = q.value \
                 UNION \
                 SELECT t1.id AS id \
                 FROM json_each(?4) q \
                 CROSS JOIN local_tracks t1 \
                   ON lower(t1.embedded_recording_mbid) = q.value \
                 WHERE t1.embedded_recording_mbid IS NOT NULL \
               ) rec \
               CROSS JOIN local_tracks ct ON ct.id = rec.id \
               CROSS JOIN local_albums cb ON cb.id = ct.local_album_id \
               LEFT JOIN local_track_external_identities ce \
                 ON ce.local_track_id = ct.id AND ",
            musicbrainz!("ce"),
            " WHERE ",
            owned_album!("cb"),
            " AND lower(",
            recording_mbid!("ce", "ct"),
            ") IN (SELECT value FROM json_each(?4)))"
        ))
        + SONG_END;
    pub(super) row SongHit for [SONG_HITS_SHORT, SONG_HITS_WORDS, SONG_HITS_BY_RECORDING] {
        id: String,
        title: String,
        title_folded: String,
        artist_name: Option<String>,
        year: Option<i32>,
        local_album_id: String,
        album_title: String,
        disc_number: i64,
        track_number: i64,
        duration_seconds: Option<f64>,
        file_format: String,
        bit_depth: Option<i64>,
        bit_rate: Option<i64>,
        sample_rate: Option<i64>,
        channels: Option<i64>,
        mbid: Option<String>,
        release_group_mbid: Option<String>,
        cover_available: bool,
        own_art: bool,
        artist_id: Option<String>,
    }
}
