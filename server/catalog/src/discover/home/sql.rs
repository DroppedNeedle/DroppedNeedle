//! Home's and the genre page's statements: the library shelves, the
//! person's plays and the albums whose art can make up a genre's collage.
//!
//! A shelf of the library keeps what the person's library shows: each is a
//! family over [`MineRule`], whose `Everything` text is the shelf as it
//! reads for everyone. The person's plays are their own history, read by
//! id.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::{hidden_from_whole, member_rows};

use crate::artwork::local::art_tracks_column;
use crate::local::sql::{
    ALBUM_RELEASE_KEY, ALBUM_RELEASE_YEAR, musicbrainz, owned_album, owned_album_indexed,
};
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// A library album on a shelf.
    fragment SHELF_SELECT = "SELECT a.id AS id, MIN(ae.release_group_mbid) AS release_group_mbid, \
         a.title AS title, a.album_artist_name AS album_artist_name, \
         MIN(aie.provider_artist_id) AS artist_mbid, "
        + ALBUM_RELEASE_YEAR
        + " AS year FROM local_albums a \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND "
        + (musicbrainz!("ae"))
        + " LEFT JOIN local_artist_external_identities aie \
           ON aie.local_artist_id = a.album_artist_id AND "
        + (musicbrainz!("aie"));
    pub(super) row ShelfAlbumColumns for family [anniversary_albums] {
        id: String,
        release_group_mbid: Option<String>,
        title: String,
        album_artist_name: Option<String>,
        artist_mbid: Option<String>,
        year: Option<i64>,
    }
    /// Owned albums of some years, up to the list of years.
    fragment ANNIVERSARY_ALBUMS_START = SHELF_SELECT
        + " WHERE "
        + (owned_album!("a"))
        + " AND a.release_sort_date IS NOT NULL AND "
        + ALBUM_RELEASE_YEAR
        + " IN (";
    /// Owned albums of some years, oldest first, in `ShelfAlbumColumns`'
    /// columns.
    family ANNIVERSARY_ALBUMS = anniversary_albums;

    /// An album `a` with its identities and own art, its artist `an`.
    fragment HOME_ALBUM_COLUMNS = "SELECT a.id AS id, a.title AS title, \
         COALESCE(an.display_name, a.album_artist_name) AS artist_name, \
         (SELECT ae.release_group_mbid FROM local_album_external_identities ae \
          WHERE ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
          AND ae.release_group_mbid IS NOT NULL ORDER BY ae.release_group_mbid LIMIT 1) AS rg, \
         (SELECT aie.provider_artist_id FROM local_artist_external_identities aie \
          WHERE aie.local_artist_id = a.album_artist_id AND aie.provider = 'musicbrainz' \
          ORDER BY aie.provider_artist_id LIMIT 1) AS artist_mbid, \
         " + ALBUM_RELEASE_YEAR + " AS year, \
         (SELECT w.version FROM local_album_artwork w WHERE w.local_album_id = a.id \
          AND w.source IN ('folder','embedded')) AS art_version ";
    /// A live album with its identities and own art.
    fragment HOME_ALBUM_SELECT = HOME_ALBUM_COLUMNS
        + "FROM local_albums a LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         WHERE a.retired_into_album_id IS NULL";
    /// The newest albums with an indexed track; an own library's by when
    /// each joined it.
    family RECENT_ALBUMS = recent_albums;
    /// Owned album ids for the daily crate shuffle.
    family CRATE_ALBUM_IDS = crate_album_ids;
    /// Hydrate a bounded set of owned album ids (`?1` JSON array) into
    /// `HomeAlbumColumns`.
    family HOME_ALBUMS_BY_IDS = home_albums_by_ids;
    /// Library albums with an indexed track, walking
    /// `idx_local_albums_release_sort_newest` in original release date order.
    family LATEST_RELEASE_ALBUMS = latest_release_albums;
    /// Albums with tracks tagged with one genre, recently changed first.
    family GENRE_ALBUMS = genre_albums;
    pub(super) row HomeAlbumColumns for family
        [recent_albums, home_albums_by_ids, latest_release_albums, genre_albums] {
        id: String,
        title: String,
        artist_name: Option<String>,
        rg: Option<String>,
        artist_mbid: Option<String>,
        year: Option<i64>,
        art_version: Option<i64>,
    }
    /// The albums a user played most since a time, with their plays: only
    /// albums the lists show, most played first, then the latest played.
    pub(super) PLAYED_ALBUMS = "WITH played AS (SELECT local_album_id AS album_id, \
         COUNT(*) AS plays, MAX(played_at) AS last_at FROM library_play_history \
         WHERE user_id = ?1 AND played_at >= ?2 AND local_album_id IS NOT NULL \
         GROUP BY local_album_id) "
        + HOME_ALBUM_COLUMNS
        + ", p.plays AS plays FROM played p JOIN local_albums a ON a.id = p.album_id \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id WHERE "
        + (owned_album!("a"))
        + " ORDER BY p.plays DESC, p.last_at DESC, a.id LIMIT ?3";
    pub(super) row PlayedAlbumColumns for [PLAYED_ALBUMS] {
        id: String,
        title: String,
        artist_name: Option<String>,
        rg: Option<String>,
        artist_mbid: Option<String>,
        year: Option<i64>,
        art_version: Option<i64>,
        plays: i64,
    }
    /// The artists with the most albums: everyone's read from the
    /// trigger-kept `library_artist_counts` via
    /// `idx_artist_counts_albums_desc`. No placeholder ranks: not the
    /// sentinel rows (by kind), and not a row tags keyed for one of the
    /// names they go by, folded as the scan folds a display name.
    family TOP_ARTISTS = top_artists;
    /// An artist `ar`'s MusicBrainz id.
    fragment ARTIST_MBID = "(SELECT aie.provider_artist_id FROM local_artist_external_identities aie \
         WHERE aie.local_artist_id = ar.id AND aie.provider = 'musicbrainz' \
         ORDER BY aie.provider_artist_id LIMIT 1) AS mbid";
    /// Artists credited (track, album or album artist) on the albums of
    /// indexed tracks tagged with one genre, by name.
    family GENRE_ARTISTS = genre_artists;
    pub(in crate::discover) row HomeArtistColumns for family [top_artists, genre_artists] {
        id: String,
        display_name: String,
        mbid: Option<String>,
        album_count: i64,
    }
    /// A user's latest plays, joined with live library album/artist ids and
    /// artwork so local-only plays carry direct links and cover URLs. Prefers
    /// the live track's current album and the play's own track artist, follows
    /// `retired_into_*` links after merges, and leaves placeholder artists
    /// (`various_artists`, `unknown`) unlinked.
    pub(super) RECENT_PLAYS = "SELECT p.track_name AS track_name, \
         p.artist_name AS artist_name, p.album_name AS album_name, \
         p.recording_mbid AS recording_mbid, \
         COALESCE(NULLIF(p.release_group_mbid, ''), \
           (SELECT ae.release_group_mbid FROM local_album_external_identities ae \
            WHERE ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
            AND ae.release_group_mbid IS NOT NULL ORDER BY ae.release_group_mbid LIMIT 1)) \
           AS release_group_mbid, \
         p.played_at AS played_at, \
         a.id AS local_album_id, \
         ar.id AS local_artist_id, \
         (SELECT aie.provider_artist_id FROM local_artist_external_identities aie \
          WHERE aie.local_artist_id = ar.id AND aie.provider = 'musicbrainz' \
          ORDER BY aie.provider_artist_id LIMIT 1) AS artist_mbid, \
         (SELECT w.version FROM local_album_artwork w WHERE w.local_album_id = a.id \
          AND w.source IN ('folder', 'embedded')) AS art_version \
         FROM library_play_history p \
         LEFT JOIN local_tracks t ON t.id = p.local_track_id \
         LEFT JOIN local_albums a0 ON a0.id = COALESCE(t.local_album_id, p.local_album_id) \
         LEFT JOIN local_albums a ON a.id = COALESCE(a0.retired_into_album_id, a0.id) \
           AND a.retired_into_album_id IS NULL \
         LEFT JOIN local_artists ar0 ON ar0.id = COALESCE(p.local_artist_id, a.album_artist_id) \
         LEFT JOIN local_artists ar ON ar.id = COALESCE(ar0.retired_into_artist_id, ar0.id) \
           AND ar.retired_into_artist_id IS NULL \
           AND ar.kind NOT IN ('various_artists', 'unknown') \
         WHERE p.user_id = ?1 \
         ORDER BY p.played_at DESC, p.id LIMIT ?2";
    pub(super) row PlayColumns for [RECENT_PLAYS] {
        track_name: String,
        artist_name: String,
        album_name: Option<String>,
        recording_mbid: Option<String>,
        release_group_mbid: Option<String>,
        played_at: Millis,
        local_album_id: Option<String>,
        local_artist_id: Option<String>,
        artist_mbid: Option<String>,
        art_version: Option<i64>,
    }
    /// The artwork revision of some folded genres.
    family GENRE_REVISIONS = genre_revisions;
    pub(super) row GenreRevision for family [genre_revisions] {
        genre_folded: String,
        value: i64,
    }
    /// Collage candidates for some genres; a genre with none still answers
    /// one row, for its revision.
    family ART_CANDIDATES = art_candidates;
    pub(super) row ArtCandidateColumns for family [art_candidates] {
        genre_folded: String,
        revision: i64,
        album_id: Option<String>,
        album_title: Option<String>,
        album_artist_name: Option<String>,
        album_artist_id: Option<String>,
        match_count: Option<i64>,
        cover_version: Option<i64>,
        content_hash: Option<String>,
        source: Option<String>,
        path: Option<String>,
        tracks: Option<String>,
    }
}

/// `len` placeholders for an `IN (...)` list.
fn marks(len: ListLen) -> String {
    vec!["?"; len.get()].join(",")
}

/// `RECENT_ALBUMS`: binds the limit. An own library walks its rows by when
/// each joined it, as its Recently added list does.
pub(in crate::discover) fn recent_albums(rule: MineRule) -> String {
    let text = if rule == MineRule::WalkOwn {
        format!(
            "{HOME_ALBUM_COLUMNS}FROM library_user_albums mine \
             INDEXED BY idx_library_user_albums_changed \
             CROSS JOIN local_albums a ON a.id = mine.local_album_id \
             LEFT JOIN local_artists an ON an.id = a.album_artist_id WHERE {} AND {} \
             ORDER BY mine.changed_at DESC, mine.local_album_id DESC LIMIT ?1",
            member_rows!("mine"),
            owned_album!("a"),
        )
    } else {
        format!(
            "{HOME_ALBUM_SELECT} AND a.has_indexed_track = 1{} \
             ORDER BY a.created_at DESC, a.id DESC LIMIT ?1",
            rule.on("a", "id")
        )
    };
    rule.text(text)
}

/// `CRATE_ALBUM_IDS`: owned album ids in `view`'s library for the daily crate
/// shuffle. Reads only ids off the owned-album index before Rust selects up to
/// 24 winners to hydrate by primary key.
pub(super) fn crate_album_ids(rule: MineRule) -> String {
    let text = if rule == MineRule::WalkOwn {
        format!(
            "SELECT mine.local_album_id \
             FROM library_user_albums mine \
             CROSS JOIN local_albums a ON a.id = mine.local_album_id \
             WHERE {} AND {}",
            member_rows!("mine"),
            owned_album!("a"),
        )
    } else {
        format!(
            "SELECT a.id FROM local_albums a \
             WHERE {} {}",
            owned_album_indexed!("a"),
            rule.on("a", "id")
        )
    };
    rule.text(text)
}

/// `HOME_ALBUMS_BY_IDS`: binds a JSON array of album ids.
pub(super) fn home_albums_by_ids(rule: MineRule) -> String {
    rule.text(format!(
        "{HOME_ALBUM_SELECT}{} AND a.id IN (SELECT value FROM json_each(?1))",
        rule.on("a", "id")
    ))
}

/// `LATEST_RELEASE_ALBUMS`: binds the limit.
pub fn latest_release_albums(rule: MineRule) -> String {
    rule.text(format!(
        "{HOME_ALBUM_SELECT} AND a.has_indexed_track = 1{} AND {ALBUM_RELEASE_KEY} > '' \
         ORDER BY {ALBUM_RELEASE_KEY} DESC, a.created_at DESC, a.id DESC LIMIT ?1",
        rule.on("a", "id")
    ))
}

/// `GENRE_ALBUMS`: binds the folded genre, then the limit.
pub(super) fn genre_albums(rule: MineRule) -> String {
    rule.text(format!(
        "{HOME_ALBUM_SELECT}{} AND a.id IN (SELECT t.local_album_id FROM local_track_genres g \
         JOIN local_tracks t ON t.id = g.local_track_id \
         WHERE g.folded_name = ?1 AND +t.availability = 'indexed') \
         ORDER BY a.updated_at DESC, a.title COLLATE NOCASE, a.id LIMIT ?2",
        rule.on("a", "id")
    ))
}

/// `TOP_ARTISTS`: binds the limit. A narrowed library counts each artist's
/// album credits (primary album artist or co-album-artist) on the albums it
/// shows: a whole library subtracts its removed albums from
/// `library_artist_counts`, and an own library drives from its member rows.
pub(in crate::discover) fn top_artists(rule: MineRule) -> String {
    if rule == MineRule::Everything {
        return format!(
            "SELECT ar.id AS id, ar.display_name AS display_name, \
             {ARTIST_MBID}, \
             s.album_count AS album_count \
             FROM library_artist_counts s \
             JOIN local_artists ar ON ar.id = s.local_artist_id \
             WHERE s.album_count_neg < 0 \
               AND ar.kind NOT IN ('various_artists', 'unknown') \
               AND s.folded_name NOT IN ('various artists', 'various', 'va', \
                 'unknown artist', 'unknown artists') \
             ORDER BY s.album_count_neg, s.folded_name, s.local_artist_id LIMIT ?1"
        );
    }
    if rule == MineRule::WalkWhole {
        return rule.text(format!(
            "WITH lim(n) AS (SELECT COALESCE(?1, 1000)), \
             removed_albums AS MATERIALIZED ( \
               SELECT oa.id, oa.album_artist_id \
               FROM library_user_albums vm INDEXED BY idx_library_user_albums_removed \
               CROSS JOIN local_albums oa ON oa.id = vm.local_album_id \
               WHERE vm.user_id = :view_user AND {} AND {} \
             ), \
             removed_credits AS ( \
               SELECT local_artist_id, COUNT(*) AS removed_count \
               FROM ( \
                 SELECT ra.album_artist_id AS local_artist_id FROM removed_albums ra \
                 UNION ALL \
                 SELECT local_artist_id FROM ( \
                   SELECT DISTINCT laa.local_artist_id, ra.id FROM removed_albums ra \
                   CROSS JOIN local_album_artists laa ON laa.local_album_id = ra.id \
                   WHERE laa.local_artist_id != ra.album_artist_id \
                 ) \
               ) \
               GROUP BY local_artist_id \
             ), \
             candidates AS ( \
               SELECT s.local_artist_id, s.folded_name, (-s.album_count_neg) AS album_count, \
                 ar.display_name \
               FROM library_artist_counts s INDEXED BY idx_artist_counts_albums_desc \
               CROSS JOIN local_artists ar ON ar.id = s.local_artist_id \
               WHERE s.album_count_neg < 0 \
                 AND ar.kind NOT IN ('various_artists', 'unknown') \
                 AND s.folded_name NOT IN ('various artists', 'various', 'va', \
                   'unknown artist', 'unknown artists') \
               ORDER BY s.album_count_neg, s.folded_name, s.local_artist_id \
               LIMIT CASE WHEN (SELECT n FROM lim) > 1000000000 THEN (SELECT n FROM lim) \
                 ELSE (SELECT n FROM lim) + (SELECT COUNT(*) FROM removed_credits) END \
             ) \
             SELECT c.local_artist_id AS id, c.display_name AS display_name, \
               (SELECT aie.provider_artist_id FROM local_artist_external_identities aie \
                WHERE aie.local_artist_id = c.local_artist_id AND aie.provider = 'musicbrainz' \
                ORDER BY aie.provider_artist_id LIMIT 1) AS mbid, \
               (c.album_count - COALESCE(rc.removed_count, 0)) AS album_count \
             FROM candidates c \
             LEFT JOIN removed_credits rc ON rc.local_artist_id = c.local_artist_id \
             WHERE c.album_count > COALESCE(rc.removed_count, 0) \
             ORDER BY album_count DESC, c.folded_name, c.local_artist_id \
             LIMIT (SELECT n FROM lim)",
            hidden_from_whole!("vm"),
            owned_album!("oa"),
        ));
    }
    rule.text(format!(
        "WITH owned AS MATERIALIZED ( \
           SELECT oa.id, oa.album_artist_id \
           FROM library_user_albums mine \
           CROSS JOIN local_albums oa ON oa.id = mine.local_album_id \
           WHERE {} AND {} \
         ), \
         credits AS ( \
           SELECT local_artist_id, COUNT(*) AS album_count \
           FROM ( \
             SELECT o.album_artist_id AS local_artist_id FROM owned o \
             UNION ALL \
             SELECT local_artist_id FROM ( \
               SELECT DISTINCT laa.local_artist_id, o.id FROM owned o \
               CROSS JOIN local_album_artists laa ON laa.local_album_id = o.id \
               WHERE laa.local_artist_id != o.album_artist_id \
             ) \
           ) \
           GROUP BY local_artist_id \
         ) \
         SELECT ar.id AS id, ar.display_name AS display_name, {ARTIST_MBID}, \
           c.album_count AS album_count \
         FROM credits c \
         CROSS JOIN local_artists ar ON ar.id = c.local_artist_id \
         WHERE ar.retired_into_artist_id IS NULL \
           AND ar.kind NOT IN ('various_artists', 'unknown') \
           AND ar.folded_name NOT IN ('various artists', 'various', 'va', \
             'unknown artist', 'unknown artists') \
         ORDER BY c.album_count DESC, ar.folded_name, ar.id LIMIT ?1",
        member_rows!("mine"),
        owned_album!("oa"),
    ))
}

/// `GENRE_ARTISTS`: binds the folded genre, then the limit.
pub(super) fn genre_artists(rule: MineRule) -> String {
    rule.text(format!(
        "WITH genre_tracks AS (SELECT track.id, track.local_album_id \
         FROM local_tracks track JOIN local_track_genres genre ON genre.local_track_id = track.id \
         WHERE +track.availability = 'indexed' AND genre.folded_name = ?1{}), \
         genre_credits(local_artist_id, local_album_id) AS (\
         SELECT lta.local_artist_id, gt.local_album_id FROM genre_tracks gt \
         JOIN local_track_artists lta ON lta.local_track_id = gt.id UNION \
         SELECT laa.local_artist_id, gt.local_album_id FROM genre_tracks gt \
         JOIN local_album_artists laa ON laa.local_album_id = gt.local_album_id UNION \
         SELECT a.album_artist_id, gt.local_album_id FROM genre_tracks gt \
         JOIN local_albums a ON a.id = gt.local_album_id) \
         SELECT ar.id AS id, ar.display_name AS display_name, \
         (SELECT aie.provider_artist_id FROM local_artist_external_identities aie \
          WHERE aie.local_artist_id = ar.id AND aie.provider = 'musicbrainz' \
          ORDER BY aie.provider_artist_id LIMIT 1) AS mbid, \
         COUNT(DISTINCT gc.local_album_id) AS album_count \
         FROM genre_credits gc JOIN local_artists ar ON ar.id = gc.local_artist_id \
         WHERE ar.retired_into_artist_id IS NULL \
         GROUP BY ar.id ORDER BY ar.display_name COLLATE NOCASE, ar.id LIMIT ?2",
        rule.on("track", "local_album_id")
    ))
}

/// `ANNIVERSARY_ALBUMS`: binds the years, then the limit.
pub(super) fn anniversary_albums(years: ListLen, rule: MineRule) -> String {
    rule.text(format!(
        "{ANNIVERSARY_ALBUMS_START}{}){} \
         GROUP BY a.id ORDER BY {ALBUM_RELEASE_YEAR} ASC, a.title COLLATE NOCASE, a.id LIMIT ?",
        marks(years),
        rule.on("a", "id")
    ))
}

/// `GENRE_REVISIONS`.
pub(super) fn genre_revisions(genres: ListLen) -> String {
    format!(
        "SELECT genre_folded, value FROM catalog_genre_artwork_revisions \
         WHERE genre_folded IN ({})",
        marks(genres)
    )
}

/// `ART_CANDIDATES`: binds a folded genre and its ordinal for each genre.
pub(super) fn art_candidates(genres: ListLen, rule: MineRule) -> String {
    let values = vec!["(?,?)"; genres.get()].join(",");
    rule.text(format!(
        "WITH requested(genre_folded, ordinal) AS (VALUES {values}), \
         candidates AS (SELECT r.genre_folded, a.id AS album_id, a.title AS album_title, \
           a.album_artist_name, a.album_artist_id, COUNT(*) AS match_count, \
           w.version AS cover_version, w.content_hash, w.source, \
           CASE WHEN w.source = 'embedded' THEN emb.file_path ELSE w.source_locator END AS path, \
           {tracks} AS tracks \
         FROM requested r JOIN local_track_genres g ON g.folded_name = r.genre_folded \
         JOIN local_tracks t ON t.id = g.local_track_id AND +t.availability = 'indexed' \
         JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL{rule} \
         JOIN local_album_artwork w ON w.local_album_id = a.id \
           AND w.source IN ('folder','embedded') \
         LEFT JOIN local_tracks emb ON emb.id = w.source_locator AND w.source = 'embedded' \
           AND emb.availability = 'indexed' \
         GROUP BY r.genre_folded, a.id) \
         SELECT r.genre_folded AS genre_folded, COALESCE(rev.value, 0) AS revision, \
           c.album_id AS album_id, c.album_title AS album_title, \
           c.album_artist_name AS album_artist_name, c.album_artist_id AS album_artist_id, \
           c.match_count AS match_count, c.cover_version AS cover_version, \
           c.content_hash AS content_hash, c.source AS source, c.path AS path, c.tracks AS tracks \
         FROM requested r \
         LEFT JOIN catalog_genre_artwork_revisions rev ON rev.genre_folded = r.genre_folded \
         LEFT JOIN candidates c ON c.genre_folded = r.genre_folded \
         ORDER BY r.ordinal, c.match_count DESC, c.album_id",
        tracks = art_tracks_column("emb"),
        rule = rule.on("a", "id")
    ))
}
