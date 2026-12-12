//! The collections stores' statements. In each playlist read that names a
//! caller, `?1` is that user's id.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::time::Millis;

use super::models::{AlbumPick, FiledKind, SourceAlbumKind};

use droppedneedle_auth::listed_user;
use droppedneedle_library::{copy_of_group, holds_recording, owns_group, verified_recordings};

/// The playlist over an alias is not one only the app writes: a list on
/// rotation (`super::rotation`) or a list Discover keeps for its owner's
/// apps (`super::discover_lists`, marked by its source).
macro_rules! not_app_kept {
    ($playlist:literal) => {
        concat!(
            "(NOT EXISTS (SELECT 1 FROM catalog_rotation_lists rl WHERE rl.playlist_id = ",
            $playlist,
            ".id) AND substr(COALESCE(",
            $playlist,
            ".source_ref, ''), 1, 14) <> 'discover-list:')"
        )
    };
}

/// The preferred cover URL for a joined local album (`$album`), its local
/// artwork row (`$art`), and its MusicBrainz identity row (`$ext`).
macro_rules! preferred_album_cover_expr {
    ($album:literal, $art:literal, $ext:literal) => {
        concat!(
            "CASE WHEN ",
            $art,
            ".local_album_id IS NOT NULL THEN '/api/v3/covers/album/' || ",
            $album,
            ".id || '?size=250&v=' || ",
            $art,
            ".version WHEN trim(COALESCE(",
            $ext,
            ".release_group_mbid, '')) != '' THEN '/api/v3/covers/album/' || ",
            $album,
            ".id || '?size=250' ELSE NULL END"
        )
    };
}

/// The playlist over an alias is one the app made for its owner: the Weekly
/// Mix, a list on rotation or a list Discover keeps for their apps. Their
/// songs are not the person's own choice.
macro_rules! made_by_app {
    ($playlist:literal) => {
        concat!(
            "(substr(COALESCE(",
            $playlist,
            ".source_ref, ''), 1, 13) = 'personal-mix:' OR NOT ",
            $crate::collections::sql::not_app_kept!($playlist),
            ")"
        )
    };
}

pub(crate) use {made_by_app, not_app_kept};

/// Resolve the default and override once per user and verified recording.
/// Keep zero overrides here so clearing a recording masks the file scores.
macro_rules! chosen_recording_ratings {
    () => {
        "chosen AS (SELECT f.user_id, f.recording, MAX(f.rating) AS rating, \
            MAX(f.rated_at) AS rated_at FROM recording_fallbacks f \
            WHERE NOT EXISTS (SELECT 1 FROM catalog_recording_ratings r \
                WHERE r.user_id = f.user_id AND r.recording_mbid = f.recording) \
            GROUP BY f.user_id, f.recording \
            UNION ALL SELECT user_id, recording, rating, rated_at FROM recording_overrides)"
    };
}

/// All effective track scores for one listener. No recording proof is read
/// for a listener using per-file ratings.
macro_rules! personal_track_ratings {
    ($user:literal) => {
        concat!(
            "WITH listener(user_id) AS (VALUES (", $user, ")), \
            mode AS MATERIALIZED (SELECT m.user_id FROM listener l \
                CROSS JOIN catalog_recording_rating_modes m ON m.user_id = l.user_id), \
            file_scores AS MATERIALIZED (SELECT r.user_id, r.item_id, r.rating, r.rated_at, \
                CASE WHEN EXISTS (SELECT 1 FROM mode) THEN (SELECT recording FROM (",
            droppedneedle_library::verified_recordings!(track "= +r.item_id"),
            ")) END AS recording FROM listener l CROSS JOIN catalog_user_ratings r \
                ON r.user_id = l.user_id AND r.item_kind = 'track'), \
            recording_fallbacks AS (SELECT user_id, recording, rating, rated_at \
                FROM file_scores WHERE recording IS NOT NULL), \
            recording_overrides AS (SELECT r.user_id, r.recording_mbid AS recording, \
                r.rating, r.rated_at FROM mode m CROSS JOIN catalog_recording_ratings r \
                ON r.user_id = m.user_id), ",
            $crate::collections::sql::chosen_recording_ratings!(),
            " SELECT item_id, rating, rated_at FROM file_scores WHERE recording IS NULL \
            UNION ALL SELECT t.id, c.rating, c.rated_at FROM chosen c \
                CROSS JOIN local_tracks t ON t.id IN (SELECT track_id FROM (",
            droppedneedle_library::verified_recordings!("= +c.recording"),
            ")) WHERE c.rating > 0"
        )
    };
}

pub(crate) use {chosen_recording_ratings, personal_track_ratings};

droppedneedle_kernel::sql! {
    /// The caller, item kind and JSON array of IDs. Read other users' scores
    /// only for the requested items and any proved copies needed for the mean.
    pub(crate) ITEM_RATINGS = "WITH asked AS MATERIALIZED (SELECT q.value AS id, \
        CASE WHEN ?2 = 'track' AND EXISTS (SELECT 1 FROM catalog_recording_rating_modes) \
            THEN (SELECT recording FROM (" + (verified_recordings!(track "= +q.value"))
        + ")) END AS recording FROM (SELECT DISTINCT value FROM json_each(?3)) q), \
        recordings AS MATERIALIZED (SELECT DISTINCT recording FROM asked WHERE recording IS NOT NULL), \
        recording_fallbacks AS (SELECT a.recording, r.user_id, r.rating, r.rated_at \
            FROM recordings a CROSS JOIN local_tracks t ON t.id IN (SELECT track_id FROM ("
        + (verified_recordings!("= +a.recording"))
        + ")) CROSS JOIN catalog_user_ratings r ON r.item_kind = 'track' AND r.item_id = t.id \
            CROSS JOIN catalog_recording_rating_modes m ON m.user_id = r.user_id), \
        recording_overrides AS (SELECT a.recording, r.user_id, r.rating, r.rated_at \
            FROM recordings a CROSS JOIN catalog_recording_ratings r ON r.recording_mbid = a.recording \
            CROSS JOIN catalog_recording_rating_modes m ON m.user_id = r.user_id), "
        + (chosen_recording_ratings!())
        + ", scores(item_id, user_id, rating) AS (SELECT a.id, r.user_id, r.rating \
            FROM asked a CROSS JOIN catalog_user_ratings r ON r.item_kind = ?2 AND r.item_id = a.id \
            WHERE a.recording IS NULL OR NOT EXISTS (SELECT 1 FROM catalog_recording_rating_modes m \
                WHERE m.user_id = r.user_id) \
            UNION ALL SELECT a.id, c.user_id, c.rating FROM asked a JOIN chosen c USING (recording) \
                WHERE c.rating > 0) \
        SELECT item_id, MAX(CASE WHEN user_id = ?1 THEN rating END), AVG(rating) \
            FROM scores GROUP BY item_id";

    /// The track IDs a listener rated, highest then most recently rated first.
    pub(super) RATED_TRACK_IDS = "SELECT item_id FROM (" + (personal_track_ratings!("?1"))
        + ") ORDER BY rating DESC, rated_at DESC, item_id";

    fragment SMART_PLAYLIST_COLUMNS = "SELECT id, name, min_rating FROM catalog_smart_playlists WHERE user_id = ?1";
    pub(super) LIST_SMART = SMART_PLAYLIST_COLUMNS + " ORDER BY name COLLATE NOCASE, id";
    pub(super) GET_SMART = SMART_PLAYLIST_COLUMNS + " AND id = ?2";
    pub(super) row SmartPlaylistRow for [LIST_SMART, GET_SMART] {
        id: String, name: String, min_rating: u8,
    }
    pub(super) COUNT_SMART = "SELECT COUNT(*) FROM catalog_smart_playlists WHERE user_id = ?1";
    pub(super) INSERT_SMART = "INSERT INTO catalog_smart_playlists (user_id, id, name, min_rating) VALUES (?1, ?2, ?3, ?4)";
    pub(super) UPDATE_SMART = "UPDATE catalog_smart_playlists SET name = ?3, min_rating = ?4 WHERE user_id = ?1 AND id = ?2";
    pub(super) DELETE_SMART = "DELETE FROM catalog_smart_playlists WHERE user_id = ?1 AND id = ?2";
    /// Per-rating-tier (`1..=5`) track counts and up to 8 candidate distinct
    /// cover URLs for one listener's rated live tracks, computed in a single
    /// query so smart-playlist lists never run per-playlist queries.
    /// Materializes `rated` starting from the listener's scores via
    /// `CROSS JOIN` so fresh databases without `ANALYZE` statistics never scan
    /// `local_tracks`.
    pub(crate) SMART_RATING_SUMMARY = "WITH rated AS MATERIALIZED ( \
         SELECT ur.rating AS rating, \
           t.title_folded AS title_folded, \
           t.id AS track_id, "
        + (preferred_album_cover_expr!("a", "w", "ae"))
        + " AS cover_url, \
           CASE \
             WHEN w.local_album_id IS NULL AND trim(COALESCE(ae.release_group_mbid, '')) != '' \
               THEN lower(trim(ae.release_group_mbid)) \
             ELSE NULL \
           END AS release_group_mbid \
         FROM (" + (personal_track_ratings!("?1")) + ") ur \
         CROSS JOIN local_tracks t ON t.id = ur.item_id AND t.availability = 'indexed' \
         CROSS JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL \
         LEFT JOIN local_album_artwork w \
           ON w.local_album_id = a.id AND w.source IN ('folder', 'embedded') \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
         WHERE ur.rating BETWEEN 1 AND 5 \
       ), \
       tier_counts AS ( \
         SELECT rating AS tier, COUNT(*) AS cnt FROM rated GROUP BY rating \
       ), \
       distinct_covers AS ( \
         SELECT rating AS tier, cover_url, release_group_mbid, \
           MIN(title_folded || char(1) || track_id) AS sort_key \
         FROM rated WHERE cover_url IS NOT NULL GROUP BY rating, cover_url, release_group_mbid \
       ), \
       top_covers AS ( \
         SELECT tier, cover_url, release_group_mbid, sort_key, \
           ROW_NUMBER() OVER (PARTITION BY tier ORDER BY sort_key, cover_url) AS rn \
         FROM distinct_covers \
       ) \
       SELECT tier, cnt AS track_count, NULL AS cover_url, NULL AS release_group_mbid, '' AS sort_key \
         FROM tier_counts \
       UNION ALL \
       SELECT tier, 0 AS track_count, cover_url, release_group_mbid, sort_key \
         FROM top_covers WHERE rn <= 8 \
       ORDER BY tier DESC, track_count DESC, sort_key ASC, cover_url ASC";
    pub(super) row SmartRatingSummaryRow for [SMART_RATING_SUMMARY] {
        tier: u8,
        track_count: i64,
        cover_url: Option<String>,
        release_group_mbid: Option<String>,
        sort_key: String,
    }

    /// The caller may read the playlist: it is theirs, it is public, or it
    /// is shared with them.
    fragment READABLE = "(COALESCE(p.user_id = ?1, 0) OR p.is_public != 0 \
         OR p.id IN (SELECT m.playlist_id FROM catalog_playlist_members m \
         WHERE m.user_id = ?1))";
    /// The playlist is the caller's.
    fragment OWNED = "p.user_id = ?1";
    /// The caller may change the playlist's songs: it is theirs, or it is
    /// shared with them to edit. A list only the app writes is nobody's to
    /// change.
    fragment EDITABLE = "((COALESCE(p.user_id = ?1, 0) OR EXISTS (SELECT 1 \
         FROM catalog_playlist_members m WHERE m.playlist_id = p.id AND m.user_id = ?1 \
         AND m.can_edit = 1)) AND " + (not_app_kept!("p")) + ")";
    /// One playlist with its aggregates, in `PlaylistRow`'s mapper order.
    /// The owner's name comes twice: as it reads to the owner, then only
    /// when they chose it, which is all anyone else may see.
    fragment PLAYLIST_COLUMNS = "SELECT p.id, p.name, p.user_id, \
         COALESCE(u.display_name, u.username), p.is_public, p.source_ref, \
         p.created_at / 1000, p.updated_at / 1000, \
         (c.playlist_id IS NOT NULL), \
         (SELECT COUNT(*) FROM catalog_playlist_tracks t WHERE t.playlist_id = p.id), \
         (SELECT SUM(CAST(t.duration_ms AS REAL)) / 1000.0 FROM catalog_playlist_tracks t \
          WHERE t.playlist_id = p.id), \
         (SELECT COUNT(*) FROM catalog_playlist_tracks t \
          WHERE t.playlist_id = p.id AND t.library_file_id IS NOT NULL), \
         (SELECT COALESCE(SUM(CAST(t.duration_ms AS REAL)), 0.0) / 1000.0 FROM catalog_playlist_tracks t \
          WHERE t.playlist_id = p.id AND t.library_file_id IS NOT NULL), \
         (SELECT m.can_edit FROM catalog_playlist_members m \
          WHERE m.playlist_id = p.id AND m.user_id = ?1), \
         EXISTS (SELECT 1 FROM catalog_playlist_members m WHERE m.playlist_id = p.id), \
         CASE WHEN " + (listed_user!("u")) + " THEN u.display_name END, \
         r.idea, r.decade, r.pinned, r.last_live_at";
    /// The tables a playlist row is read from. A list on rotation has its
    /// row in `catalog_rotation_lists`.
    fragment PLAYLIST_FROM = " FROM catalog_playlists p \
         LEFT JOIN auth_users u ON u.id = p.user_id \
         LEFT JOIN catalog_playlist_covers c ON c.playlist_id = p.id \
         LEFT JOIN catalog_rotation_lists r ON r.playlist_id = p.id";
    /// The list order.
    fragment BY_NAME = " ORDER BY p.name COLLATE NOCASE, p.id";
    /// Live library artwork and identity joins for a playlist entry `t`.
    fragment PLAYLIST_ENTRY_ART_JOINS = " LEFT JOIN local_tracks lt \
         ON lt.id = t.library_file_id AND lt.availability = 'indexed' \
         LEFT JOIN local_albums la \
         ON la.id = lt.local_album_id AND la.retired_into_album_id IS NULL \
         LEFT JOIN local_album_artwork lw \
         ON lw.local_album_id = la.id AND lw.source IN ('folder', 'embedded') \
         LEFT JOIN local_album_external_identities lae \
         ON lae.local_album_id = la.id AND lae.provider = 'musicbrainz'";
    /// Resolved cover URL for a playlist entry `t` joined with
    /// `PLAYLIST_ENTRY_ART_JOINS`: the linked album's preferred cover when
    /// available, else the entry's saved non-empty `cover_url`.
    fragment PLAYLIST_ENTRY_COVER = "COALESCE("
        + (preferred_album_cover_expr!("la", "lw", "lae"))
        + ", NULLIF(t.cover_url, ''))";
    /// Whether playlist entry `t` joined with `PLAYLIST_ENTRY_ART_JOINS`
    /// resolves to a non-empty cover URL.
    fragment PLAYLIST_ENTRY_HAS_COVER = "(lw.local_album_id IS NOT NULL \
         OR trim(COALESCE(lae.release_group_mbid, '')) != '' \
         OR NULLIF(t.cover_url, '') IS NOT NULL)";
    /// One entry, in `PlaylistTrack`'s mapper order.
    fragment TRACK_COLUMNS = "SELECT t.id, t.position, t.track_name, t.artist_name, t.album_name, \
         t.album_id, t.artist_id, t.track_source_id, "
        + PLAYLIST_ENTRY_COVER
        + ", t.source_type, t.available_sources, \
         t.format, t.track_number, t.disc_number, t.duration_ms / 1000.0, t.created_at / 1000, \
         t.plex_rating_key, t.library_file_id, t.recording_mbid \
         FROM catalog_playlist_tracks t"
        + PLAYLIST_ENTRY_ART_JOINS;

    /// Every playlist, then whether the caller may read it. A private
    /// playlist with no owner is left out unless `?2`, an admin asking.
    /// Another person's list only the app writes is left out for everyone,
    /// even as a private stub.
    pub(super) LIST_ALL = PLAYLIST_COLUMNS + ", " + READABLE + PLAYLIST_FROM
        + " WHERE (p.user_id IS NOT NULL OR p.is_public != 0 OR ?2) \
         AND (" + (not_app_kept!("p")) + " OR p.user_id = ?1)" + BY_NAME;
    /// The playlists the caller may read.
    pub(super) LIST_READABLE = PLAYLIST_COLUMNS + PLAYLIST_FROM + " WHERE " + READABLE + BY_NAME;
    /// The first `?2` entry covers of each playlist the caller may read.
    pub(super) LIST_COVERS = "SELECT r.playlist_id, r.cover_url FROM (SELECT t.playlist_id, "
        + PLAYLIST_ENTRY_COVER
        + " AS cover_url, ROW_NUMBER() OVER (PARTITION BY t.playlist_id ORDER BY t.position) AS rank \
         FROM catalog_playlist_tracks t"
        + PLAYLIST_ENTRY_ART_JOINS
        + " WHERE t.playlist_id IN (SELECT p.id FROM catalog_playlists p WHERE " + READABLE + ") \
         AND " + PLAYLIST_ENTRY_HAS_COVER + ") r \
         WHERE r.rank <= ?2 ORDER BY r.playlist_id, r.rank";
    /// One playlist `?2` the caller may read.
    pub(super) GET_READABLE = PLAYLIST_COLUMNS + PLAYLIST_FROM
        + " WHERE p.id = ?2 AND " + READABLE;
    /// One playlist `?2` of the caller's.
    pub(super) GET_OWNED = PLAYLIST_COLUMNS + PLAYLIST_FROM + " WHERE p.id = ?2 AND " + OWNED;
    /// Whether the caller owns playlist `?2`, which they may read.
    pub(super) READABLE_OWNER = "SELECT COALESCE(p.user_id = ?1, 0) FROM catalog_playlists p \
         WHERE p.id = ?2 AND " + READABLE;
    /// Whether the caller may change the songs of playlist `?2`, which
    /// they may read.
    pub(super) READABLE_EDITOR = "SELECT " + EDITABLE + " FROM catalog_playlists p \
         WHERE p.id = ?2 AND " + READABLE;
    /// The first `?2` entry covers of one playlist `?1`.
    pub(super) PLAYLIST_COVERS = "SELECT " + PLAYLIST_ENTRY_COVER
        + " AS cover_url FROM catalog_playlist_tracks t"
        + PLAYLIST_ENTRY_ART_JOINS
        + " WHERE t.playlist_id = ?1 AND " + PLAYLIST_ENTRY_HAS_COVER
        + " ORDER BY t.position LIMIT ?2";
    /// The entries of playlist `?2`, which the caller may read.
    pub(super) TRACKS_READABLE = TRACK_COLUMNS
        + " WHERE t.playlist_id = (SELECT p.id FROM catalog_playlists p WHERE p.id = ?2 AND "
        + READABLE + ") ORDER BY t.position";
    /// The entries of playlist `?2`, the caller's.
    pub(super) TRACKS_OWNED = TRACK_COLUMNS
        + " WHERE t.playlist_id = (SELECT p.id FROM catalog_playlists p WHERE p.id = ?2 AND "
        + OWNED + ") ORDER BY t.position";
    /// The uploaded cover of playlist `?2`, which the caller may read.
    pub(super) COVER_READABLE = "SELECT c.content_type, c.image FROM catalog_playlist_covers c \
         JOIN catalog_playlists p ON p.id = c.playlist_id WHERE c.playlist_id = ?2 AND " + READABLE;
    /// The uploaded cover of playlist `?2`, the caller's.
    pub(super) COVER_OWNED = "SELECT c.content_type, c.image FROM catalog_playlist_covers c \
         JOIN catalog_playlists p ON p.id = c.playlist_id WHERE c.playlist_id = ?2 AND " + OWNED;
    /// The caller's playlist imported from source `?2`.
    pub(super) FIND_BY_SOURCE = "SELECT id FROM catalog_playlists WHERE user_id = ?1 AND source_ref = ?2";
    /// For each `[track, artist, album]` in the JSON array `?2`, by its
    /// index, the playlists the caller may read holding an entry with
    /// exactly those names, but the lists Discover keeps for apps, which the
    /// web UI does not show.
    pub(super) MEMBERSHIP = "WITH readable(id) AS MATERIALIZED \
         (SELECT p.id FROM catalog_playlists p WHERE " + READABLE
        + " AND substr(COALESCE(p.source_ref, ''), 1, 14) <> 'discover-list:'), \
         q(idx, track_name, artist_name, album_name) AS \
         (SELECT key, json_extract(value, '$[0]'), json_extract(value, '$[1]'), \
         json_extract(value, '$[2]') FROM json_each(?2)) \
         SELECT DISTINCT q.idx, t.playlist_id FROM readable r \
         CROSS JOIN catalog_playlist_tracks t ON t.playlist_id = r.id \
         JOIN q ON q.track_name = t.track_name \
         AND q.artist_name = t.artist_name AND q.album_name = t.album_name \
         ORDER BY q.idx, t.playlist_id";

    /// Whether playlist `?1` is user `?2`'s to change: theirs and not a
    /// list only the app writes.
    pub(super) OWNED_GUARD = "SELECT 1 FROM catalog_playlists p WHERE p.id = ?1 \
         AND p.user_id = ?2 AND " + (not_app_kept!("p"));
    /// Whether user `?1` may change the songs of playlist `?2`.
    pub(super) EDIT_GUARD = "SELECT 1 FROM catalog_playlists p WHERE p.id = ?2 AND " + EDITABLE;
    /// Stamp playlist `?2` as changed at `?1`, milliseconds.
    pub(super) STAMP = "UPDATE catalog_playlists SET updated_at = ?1 WHERE id = ?2";
    /// Stamp user `?3`'s playlist `?2` as changed at `?1`, milliseconds,
    /// unless it is a list only the app writes.
    pub(super) TOUCH = "UPDATE catalog_playlists SET updated_at = ?1 \
         WHERE id = ?2 AND user_id = ?3 AND " + (not_app_kept!("catalog_playlists"));
    /// One empty private playlist made at `?3`, milliseconds.
    pub(super) INSERT_PLAYLIST = "INSERT INTO catalog_playlists (id, name, created_at, \
         updated_at, source_ref, user_id, is_public) VALUES (?1, ?2, ?3, ?3, ?4, ?5, 0)";
    /// Rename user `?3`'s playlist `?2`, unless it is a list only the app
    /// writes.
    pub(super) RENAME = "UPDATE catalog_playlists SET name = ?1 WHERE id = ?2 AND user_id = ?3 \
         AND " + (not_app_kept!("catalog_playlists"));
    /// Set the public flag of user `?3`'s playlist `?2`, unless it is a
    /// list only the app writes.
    pub(super) SET_PUBLIC = "UPDATE catalog_playlists SET is_public = ?1 \
         WHERE id = ?2 AND user_id = ?3 AND " + (not_app_kept!("catalog_playlists"));
    /// Delete user `?2`'s playlist `?1`; its entries and cover go with it.
    pub(super) DELETE_PLAYLIST = "DELETE FROM catalog_playlists WHERE id = ?1 AND user_id = ?2";
    /// Delete playlist `?1` if it has no owner; its entries and cover go
    /// with it.
    pub(super) DELETE_STRAY = "DELETE FROM catalog_playlists WHERE id = ?1 AND user_id IS NULL";
    /// The library tracks of user `?1`'s list from source `?2`, in order.
    pub(super) SOURCE_LIST_FILES = "SELECT t.library_file_id FROM catalog_playlist_tracks t \
         JOIN catalog_playlists p ON p.id = t.playlist_id \
         WHERE p.user_id = ?1 AND p.source_ref = ?2 ORDER BY t.position";
    /// Whether account `?1` is there.
    pub(super) ACCOUNT_THERE = "SELECT EXISTS (SELECT 1 FROM auth_users WHERE id = ?1)";
    /// Every list Discover keeps for user `?1`'s apps: its id, source and
    /// name.
    pub(super) DISCOVER_LISTS_OF = "SELECT id, source_ref, name FROM catalog_playlists \
         WHERE user_id = ?1 AND substr(source_ref, 1, 14) = 'discover-list:' ORDER BY id";
    pub(super) row DiscoverListRow for [DISCOVER_LISTS_OF] {
        id: String,
        source_ref: String,
        name: String,
    }
    /// Name user `?3`'s list Discover keeps `?2` `?1`.
    pub(super) DISCOVER_LIST_RENAME = "UPDATE catalog_playlists SET name = ?1 \
         WHERE id = ?2 AND user_id = ?3 AND substr(source_ref, 1, 14) = 'discover-list:'";
    /// Delete user `?2`'s list Discover keeps `?1`; its entries go with it.
    pub(super) DISCOVER_LIST_DELETE = "DELETE FROM catalog_playlists \
         WHERE id = ?1 AND user_id = ?2 AND substr(source_ref, 1, 14) = 'discover-list:'";
    /// Delete every list Discover keeps for user `?1`'s apps.
    pub(super) DISCOVER_LISTS_DELETE = "DELETE FROM catalog_playlists WHERE user_id = ?1 \
         AND substr(source_ref, 1, 14) = 'discover-list:'";
    /// One playlist as a write left it: name, flag and made time in epoch
    /// seconds.
    pub(super) SAVED = "SELECT name, is_public, created_at / 1000 \
         FROM catalog_playlists WHERE id = ?1";
    /// Entry ids in position order.
    pub(super) ENTRY_ORDER = "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
         ORDER BY position";
    /// The entries of playlist `?1` in position order, with their library
    /// file and whether a source song row names them: what a rewrite
    /// matches the new list against.
    pub(super) ENTRY_FILES = "SELECT t.id AS id, t.library_file_id AS library_file_id, \
         EXISTS (SELECT 1 FROM catalog_playlist_source_songs s WHERE s.entry_id = t.id) \
         AS has_source FROM catalog_playlist_tracks t WHERE t.playlist_id = ?1 \
         ORDER BY t.position";
    /// One entry as a rewrite reads it.
    pub(super) row EntryFile for [ENTRY_FILES] {
        id: String,
        library_file_id: Option<String>,
        has_source: bool,
    }
    /// Place one entry.
    pub(super) SET_POSITION = "UPDATE catalog_playlist_tracks SET position = ?1 WHERE id = ?2";
    /// One entry with its length `?16` and made time `?17`, milliseconds.
    pub(super) INSERT_ENTRY = "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, \
         track_name, artist_name, album_name, album_id, artist_id, track_source_id, \
         cover_url, source_type, available_sources, format, track_number, disc_number, \
         duration_ms, created_at, plex_rating_key, library_file_id, recording_mbid, isrc) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
         ?18, ?19, ?20, ?21)";
    /// Every entry of one playlist.
    pub(super) CLEAR_ENTRIES = "DELETE FROM catalog_playlist_tracks WHERE playlist_id = ?1";
    /// One entry of one playlist.
    pub(super) REMOVE_ENTRY = "DELETE FROM catalog_playlist_tracks WHERE playlist_id = ?1 AND id = ?2";
    /// Whether playlist `?1` holds entry `?2`.
    pub(super) ENTRY_EXISTS = "SELECT 1 FROM catalog_playlist_tracks WHERE playlist_id = ?1 AND id = ?2";
    /// An entry's preferred source. A recording belongs to the source that
    /// gave it, so another source starts with none.
    pub(super) SET_SOURCE_TYPE = "UPDATE catalog_playlist_tracks SET source_type = ?1, \
         recording_mbid = CASE WHEN source_type = ?1 THEN recording_mbid END \
         WHERE id = ?2 AND playlist_id = ?3";
    /// An entry's known sources, as a JSON list.
    pub(super) SET_AVAILABLE_SOURCES = "UPDATE catalog_playlist_tracks SET available_sources = ?1 \
         WHERE id = ?2 AND playlist_id = ?3";
    /// The albums that own entry `e`'s release group.
    fragment ENTRY_OWNERS = (owns_group!("= lower(e.album_id)"));
    /// Entry `e` names a source but lists none it plays from, as a song
    /// saved from YouTube is. A local entry that names its file (as v2
    /// left some) plays by that id and is not one.
    fragment SOURCE_UNLISTED = "e.source_type <> '' \
         AND COALESCE(e.available_sources, '[]') IN ('[]', '') \
         AND NOT (e.source_type = 'local' AND COALESCE(e.track_source_id, '') <> '')";
    /// Entry `e` has no library file, and no source or one it does not list:
    /// an entry the library's copy may be linked to.
    fragment UNLINKED = "e.library_file_id IS NULL AND (e.source_type = '' OR "
        + SOURCE_UNLISTED + ")";
    /// Entry `e` keeps its source when linked: one other than the library,
    /// with an id to play it by.
    fragment KEEPS_SOURCE = "e.source_type NOT IN ('', 'local') \
         AND COALESCE(e.track_source_id, '') <> ''";
    /// The caller's playlist `?2`'s entries with no library file and no
    /// source they list, each with the indexed library tracks on the albums
    /// that own its release group, entry by entry in playlist order. An
    /// entry's tracks come first from the copy a lookup by its group opens,
    /// then album by album.
    pub(super) LIBRARY_COPY_CANDIDATES = "SELECT e.id AS entry_id, e.track_name AS entry_title, \
         COALESCE(e.disc_number, 1) AS entry_disc, e.track_number AS entry_track, \
         t.id AS track_id, t.title AS track_title, t.disc_number AS track_disc, \
         t.track_number AS track_number \
         FROM catalog_playlist_tracks e JOIN local_tracks t \
         ON t.local_album_id IN (SELECT album_id FROM (" + ENTRY_OWNERS + ")) \
         AND +t.availability = 'indexed' \
         WHERE e.playlist_id = (SELECT p.id FROM catalog_playlists p WHERE p.id = ?2 AND "
        + OWNED + ") AND " + UNLINKED + " AND e.album_id IS NOT NULL \
         ORDER BY e.position, t.local_album_id IS NOT ("
        + (copy_of_group!("= lower(e.album_id)"))
        + "), t.local_album_id, t.disc_number, t.track_number, t.id";
    /// An entry with no source yet and a library track that may be its copy.
    pub(super) row LibraryCopyCandidate for [LIBRARY_COPY_CANDIDATES] {
        entry_id: String,
        entry_title: String,
        entry_disc: i64,
        entry_track: Option<i64>,
        track_id: String,
        track_title: String,
        track_disc: i64,
        track_number: i64,
    }
    /// The caller's playlist `?2`'s unlinked entries that name a recording,
    /// each with the one indexed library track holding that recording (see
    /// `holds_recording!`): the copy of the entry's own release group first,
    /// then by album age, then by track id. An entry whose recording
    /// nothing holds on proof answers no track.
    pub(super) LIBRARY_COPY_BY_RECORDING = "SELECT r.entry_id, r.track_id FROM ( \
         SELECT e.id AS entry_id, e.position AS position, \
         (SELECT h.track_id FROM (" + (holds_recording!("= lower(e.recording_mbid)", "'musicbrainz'")) + ") h \
         ORDER BY h.album_id IS NOT ("
        + (copy_of_group!("= lower(e.album_id)"))
        + "), h.album_created_at, h.track_id LIMIT 1) AS track_id \
         FROM catalog_playlist_tracks e \
         WHERE e.playlist_id = (SELECT p.id FROM catalog_playlists p WHERE p.id = ?2 AND "
        + OWNED + ") AND " + UNLINKED + " \
         AND trim(COALESCE(e.recording_mbid, '')) <> '') r \
         ORDER BY r.position, r.track_id";
    /// An unlinked entry pointed at the library track holding its recording,
    /// when one holds it on proof.
    pub(super) row LibraryCopyByRecording for [LIBRARY_COPY_BY_RECORDING] {
        entry_id: String,
        track_id: Option<String>,
    }
    /// Point entry `?3` of the caller's playlist `?2`, still without a
    /// library file or a source it lists, at library track `?4` while that
    /// track is indexed. The library becomes its source, unless it keeps
    /// its own (`KEEPS_SOURCE`): that stays its source and id, listed after
    /// the library, so the library's copy plays first and the old source
    /// can still be picked. A recording belongs to the source that gave it,
    /// so one from a source given up goes with it.
    pub(super) LINK_LIBRARY_COPY = "UPDATE catalog_playlist_tracks AS e SET library_file_id = ?4, \
         track_source_id = CASE WHEN " + KEEPS_SOURCE + " THEN e.track_source_id ELSE ?4 END, \
         available_sources = CASE WHEN " + KEEPS_SOURCE
        + " THEN json_array('local', e.source_type) ELSE '[\"local\"]' END, \
         recording_mbid = CASE WHEN e.source_type IN ('', 'local') OR " + KEEPS_SOURCE
        + " THEN e.recording_mbid END, \
         source_type = CASE WHEN " + KEEPS_SOURCE + " THEN e.source_type ELSE 'local' END \
         WHERE e.id = ?3 AND e.playlist_id = (SELECT p.id FROM catalog_playlists p \
         WHERE p.id = ?2 AND " + OWNED + ") AND " + UNLINKED + " \
         AND EXISTS (SELECT 1 FROM local_tracks t WHERE t.id = ?4 AND +t.availability = 'indexed')";
    /// Every playlist, with its owner, holding an entry with no library
    /// file and no source it lists whose release group an album with an
    /// indexed track owns, or whose recording the library holds on proof:
    /// the ones a link pass opens. Entries with no source are read through
    /// their own index; the few with an unlisted source are found by a pass
    /// over the rest.
    pub(super) PLAYLISTS_TO_LINK = "SELECT p.user_id AS user_id, p.id AS playlist_id \
         FROM catalog_playlist_tracks e JOIN catalog_playlists p ON p.id = e.playlist_id \
         WHERE e.source_type = '' AND e.library_file_id IS NULL AND e.album_id IS NOT NULL \
         AND p.user_id IS NOT NULL AND EXISTS (SELECT 1 FROM local_tracks t \
         WHERE t.local_album_id IN (SELECT album_id FROM (" + ENTRY_OWNERS + ")) \
         AND +t.availability = 'indexed') \
         UNION SELECT p.user_id, p.id \
         FROM catalog_playlist_tracks e JOIN catalog_playlists p ON p.id = e.playlist_id \
         WHERE " + SOURCE_UNLISTED + " AND e.library_file_id IS NULL AND e.album_id IS NOT NULL \
         AND p.user_id IS NOT NULL AND EXISTS (SELECT 1 FROM local_tracks t \
         WHERE t.local_album_id IN (SELECT album_id FROM (" + ENTRY_OWNERS + ")) \
         AND +t.availability = 'indexed') \
         UNION SELECT p.user_id, p.id \
         FROM catalog_playlist_tracks e JOIN catalog_playlists p ON p.id = e.playlist_id \
         WHERE " + UNLINKED + " AND p.user_id IS NOT NULL \
         AND trim(COALESCE(e.recording_mbid, '')) <> '' \
         AND EXISTS (SELECT 1 FROM (" + (holds_recording!("= lower(e.recording_mbid)", "'musicbrainz'")) + ") h) \
         ORDER BY user_id, playlist_id";
    /// A playlist a link pass opens, and its owner.
    pub(super) row PlaylistToLink for [PLAYLISTS_TO_LINK] {
        user_id: String,
        playlist_id: String,
    }
    /// The entries of playlist `?1` with no source, no file and no album
    /// that name a title, an artist and an album, in playlist order: the
    /// songs an identify job proves albums for.
    pub(super) ENTRIES_TO_IDENTIFY = "SELECT id AS entry_id, track_name, artist_name, \
         album_name, isrc FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
         AND source_type = '' AND library_file_id IS NULL AND album_id IS NULL \
         AND trim(track_name) <> '' AND trim(artist_name) <> '' AND trim(album_name) <> '' \
         ORDER BY position";
    /// A song an identify job proves the album of.
    pub(super) row EntryToIdentify for [ENTRIES_TO_IDENTIFY] {
        entry_id: String,
        track_name: String,
        artist_name: String,
        album_name: String,
        isrc: Option<String>,
    }
    /// Give entry `?2` of playlist `?1` release group `?3`, cover `?4` and,
    /// when `?5` is set, recording `?5`, while it still has no source, no
    /// file and no album.
    pub(super) SET_ENTRY_ALBUM = "UPDATE catalog_playlist_tracks SET album_id = ?3, \
         cover_url = ?4, recording_mbid = COALESCE(?5, recording_mbid) \
         WHERE id = ?2 AND playlist_id = ?1 AND album_id IS NULL AND source_type = '' \
         AND library_file_id IS NULL";
    /// Every source song playlist `?1` took.
    pub(super) CLEAR_SOURCE_SONGS = "DELETE FROM catalog_playlist_source_songs \
         WHERE playlist_id = ?1";
    /// Playlist `?1` took source song `?2` as entry `?3` at `?4`, with what
    /// the source said about its album: id `?5`, title `?6`, artist `?7`,
    /// kind `?8` and track count `?9`. A song the playlist lists twice is
    /// kept once, with its first entry.
    pub(super) INSERT_SOURCE_SONG = "INSERT INTO catalog_playlist_source_songs \
         (playlist_id, source_song_id, entry_id, seen_at, album_source_id, album_title, \
         album_artist, album_kind, album_tracks) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT (playlist_id, source_song_id) DO NOTHING";
    /// Give entry `?1` the ISRC `?2` its source gives, while it has none:
    /// entries written before playlists kept ISRCs have none.
    pub(super) FILL_ENTRY_ISRC = "UPDATE catalog_playlist_tracks SET isrc = ?2 \
         WHERE id = ?1 AND isrc IS NULL AND ?2 IS NOT NULL";
    /// [`FILL_ENTRY_ISRC`] for the entry of playlist `?1`'s source song
    /// `?2`, with ISRC `?3`.
    pub(super) FILL_SOURCE_ISRC = "UPDATE catalog_playlist_tracks SET isrc = ?3 \
         WHERE isrc IS NULL AND ?3 IS NOT NULL AND id = (SELECT entry_id \
         FROM catalog_playlist_source_songs WHERE playlist_id = ?1 AND source_song_id = ?2)";
    /// Playlist `?1`'s source song `?2`, not followed up, is looked for at
    /// the next pass.
    pub(super) LOOK_NOW = "UPDATE catalog_playlist_source_songs SET look_again_at = NULL \
         WHERE playlist_id = ?1 AND source_song_id = ?2 AND followed_up_at IS NULL";
    /// Whether playlist `?1` took source song `?2` before.
    pub(super) SOURCE_SONG_SEEN = "SELECT 1 FROM catalog_playlist_source_songs \
         WHERE playlist_id = ?1 AND source_song_id = ?2";
    /// Whether playlist `?1` took any source song.
    pub(super) HAS_SOURCE_SONGS = "SELECT EXISTS (SELECT 1 FROM catalog_playlist_source_songs \
         WHERE playlist_id = ?1)";
    /// The source songs playlist `?1` took.
    pub(super) SOURCE_SONG_IDS = "SELECT source_song_id FROM catalog_playlist_source_songs \
         WHERE playlist_id = ?1";
    /// The entries of playlist `?1` in playlist order, with the names an
    /// import wrote: what a playlist imported before its songs were kept is
    /// told apart by.
    pub(super) ENTRY_NAMES = "SELECT id AS entry_id, track_name, artist_name \
         FROM catalog_playlist_tracks WHERE playlist_id = ?1 ORDER BY position";
    /// One entry and the names it carries.
    pub(super) row EntryNamed for [ENTRY_NAMES] {
        entry_id: String,
        track_name: String,
        artist_name: String,
    }
    /// Playlist `?1`'s owner and where it came from, when it has an owner.
    pub(super) PLAYLIST_SOURCE = "SELECT user_id, source_ref FROM catalog_playlists \
         WHERE id = ?1 AND user_id IS NOT NULL";
    /// A playlist's owner and where it came from.
    pub(super) row PlaylistSource for [PLAYLIST_SOURCE] {
        user_id: String,
        source_ref: Option<String>,
    }
    /// The songs playlist `?1` took from its source that a sync has not
    /// followed up: entries still there that do not play yet, with no look
    /// put off past `?2`.
    pub(super) OPEN_SOURCE_SONG_COUNT = "SELECT COUNT(*) FROM catalog_playlist_source_songs s \
         JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.playlist_id = ?1 AND s.followed_up_at IS NULL \
         AND e.library_file_id IS NULL AND e.source_type = '' \
         AND (s.look_again_at IS NULL OR s.look_again_at <= ?2)";
    /// The songs playlist `?1` took from its source that a sync has not
    /// followed up and whose next look for an album is due by `?2`, with
    /// their entries, in playlist order; only those with no album yet when
    /// `?3`.
    pub(super) OPEN_SOURCE_SONGS = "SELECT s.source_song_id AS song_id, e.id AS entry_id, \
         e.track_name AS track_name, e.artist_name AS artist_name, e.album_name AS album_name, \
         e.album_id AS album_id, e.recording_mbid AS recording_mbid, e.isrc AS isrc, \
         e.duration_ms AS duration_ms, \
         (e.library_file_id IS NOT NULL OR e.source_type <> '' \
          OR COALESCE(e.available_sources, '[]') NOT IN ('[]', '')) AS playable, \
         s.album_source_id AS album_source_id, s.album_title AS album_title, \
         s.album_artist AS album_artist, s.album_kind AS album_kind, \
         s.album_tracks AS album_tracks, s.album_pick AS album_pick, s.looks AS looks \
         FROM catalog_playlist_source_songs s JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.playlist_id = ?1 AND s.followed_up_at IS NULL \
         AND (s.look_again_at IS NULL OR s.look_again_at <= ?2) \
         AND (?3 = 0 OR e.album_id IS NULL) ORDER BY e.position";
    /// One song a sync still has to follow up.
    pub(super) row OpenSourceSongColumns for [OPEN_SOURCE_SONGS] {
        song_id: String,
        entry_id: String,
        track_name: String,
        artist_name: String,
        album_name: String,
        album_id: Option<String>,
        recording_mbid: Option<String>,
        isrc: Option<String>,
        duration_ms: Option<i64>,
        playable: bool,
        album_source_id: Option<String>,
        album_title: String,
        album_artist: String,
        album_kind: Option<SourceAlbumKind>,
        album_tracks: Option<u32>,
        album_pick: Option<AlbumPick>,
        looks: i64,
    }
    /// The release groups playlist `?1`'s entries were given, by the
    /// source album their songs are on: none moved to an artist's own album.
    pub(super) PLACED_ALBUMS = "SELECT s.album_source_id AS album_source_id, \
         lower(e.album_id) AS album_id \
         FROM catalog_playlist_source_songs s JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.playlist_id = ?1 AND s.album_source_id IS NOT NULL AND e.album_id IS NOT NULL \
         AND s.album_pick IS NOT 'own_album' ORDER BY e.position";
    /// A source album and the release group one of its songs was given.
    pub(super) row PlacedAlbum for [PLACED_ALBUMS] {
        album_source_id: String,
        album_id: String,
    }
    /// The titles and ISRCs of playlist `?1`'s songs on source album `?2`.
    pub(super) SOURCE_ALBUM_SONGS = "SELECT e.track_name AS track_name, e.isrc AS isrc \
         FROM catalog_playlist_source_songs s JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.playlist_id = ?1 AND s.album_source_id = ?2 ORDER BY e.position";
    /// One song of a source album.
    pub(super) row SourceAlbumSong for [SOURCE_ALBUM_SONGS] {
        track_name: String,
        isrc: Option<String>,
    }
    /// The entries of playlist `?1` a sync asks for at its next pass: not
    /// followed up, with no look put off past `?2` (one put off is a song
    /// the sync tried and could not ask for).
    pub(super) OPEN_SOURCE_ENTRIES = "SELECT entry_id FROM catalog_playlist_source_songs \
         WHERE playlist_id = ?1 AND followed_up_at IS NULL AND entry_id IS NOT NULL \
         AND (look_again_at IS NULL OR look_again_at <= ?2)";
    /// Give entry `?2` of playlist `?1`, still on release group `?3` (or on
    /// none, when `?3` is NULL) with no file and no source, the artist's own
    /// album `?4`: its cover `?5`,
    /// its title `?6` and, when known, the recording `?7` on it.
    pub(super) MOVE_TO_OWN_ALBUM = "UPDATE catalog_playlist_tracks SET album_id = ?4, \
         cover_url = ?5, album_name = ?6, recording_mbid = ?7 \
         WHERE id = ?2 AND playlist_id = ?1 AND lower(album_id) IS ?3 AND source_type = '' \
         AND library_file_id IS NULL";
    /// Playlist `?1`'s source song `?2` was moved off the source's filing.
    pub(super) PICK_OWN_ALBUM = "UPDATE catalog_playlist_source_songs \
         SET album_pick = 'own_album' WHERE playlist_id = ?1 AND source_song_id = ?2";
    /// The song a sync moved from its source's filing that playlist `?1`'s
    /// entry `?2` is, with the entry's album and recording now, the request
    /// the sync filed for it, and whether that request covers another of
    /// the playlist's songs too.
    pub(super) MOVED_SONG = "SELECT s.source_song_id AS song_id, \
         s.album_source_id AS album_source_id, s.album_title AS album_title, \
         s.album_artist AS album_artist, s.album_kind AS album_kind, \
         s.album_tracks AS album_tracks, lower(e.album_id) AS album_id, \
         e.recording_mbid AS recording_mbid, s.filed_kind AS filed_kind, \
         s.filed_key AS filed_key, EXISTS (SELECT 1 FROM catalog_playlist_source_songs o \
         WHERE o.playlist_id = s.playlist_id AND o.filed_kind = s.filed_kind \
         AND o.filed_key = s.filed_key AND o.source_song_id <> s.source_song_id) AS filed_shared \
         FROM catalog_playlist_source_songs s JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.playlist_id = ?1 AND s.entry_id = ?2 AND s.album_pick = 'own_album'";
    /// A song a sync moved, and where it is now.
    pub(super) row MovedSongColumns for [MOVED_SONG] {
        song_id: String,
        album_source_id: Option<String>,
        album_title: String,
        album_artist: String,
        album_kind: Option<SourceAlbumKind>,
        album_tracks: Option<u32>,
        album_id: Option<String>,
        recording_mbid: Option<String>,
        filed_kind: Option<FiledKind>,
        filed_key: Option<String>,
        filed_shared: bool,
    }
    /// Put playlist `?1`'s entry `?2`, still on the artist's own album `?3`
    /// with no file and no source, back on its source's album: release
    /// group `?4` (none when nothing proves one), cover `?5`, title `?6`.
    pub(super) KEEP_SOURCE_ALBUM = "UPDATE catalog_playlist_tracks SET album_id = ?4, \
         cover_url = ?5, album_name = ?6, recording_mbid = NULL \
         WHERE id = ?2 AND playlist_id = ?1 AND lower(album_id) = ?3 AND source_type = '' \
         AND library_file_id IS NULL";
    /// A person kept playlist `?1`'s source song `?2` on its source's
    /// album: a sync asks for it there, from its first look.
    pub(super) PICK_SOURCE_ALBUM = "UPDATE catalog_playlist_source_songs \
         SET album_pick = 'kept_spotify', followed_up_at = NULL, filed_kind = NULL, \
         filed_key = NULL, looks = 0, look_again_at = NULL \
         WHERE playlist_id = ?1 AND source_song_id = ?2";
    /// The source's album of each of playlist `?1`'s entries a sync moved
    /// to the artist's own album.
    pub(super) LISTED_ON = "SELECT entry_id, album_title FROM catalog_playlist_source_songs \
         WHERE playlist_id = ?1 AND album_pick = 'own_album' AND entry_id IS NOT NULL";
    /// An entry and the album its source lists it on.
    pub(super) row ListedOn for [LISTED_ON] {
        entry_id: String,
        album_title: String,
    }
    /// A sync followed up playlist `?1`'s source song `?2` at `?3`.
    pub(super) FOLLOW_UP_SOURCE_SONG = "UPDATE catalog_playlist_source_songs \
         SET followed_up_at = ?3 WHERE playlist_id = ?1 AND source_song_id = ?2 \
         AND followed_up_at IS NULL";
    /// A sync filed a request of kind `?4` for MusicBrainz id `?5` that
    /// covers playlist `?1`'s source song `?2`, at `?3`.
    pub(super) FILE_SOURCE_SONG = "UPDATE catalog_playlist_source_songs \
         SET followed_up_at = ?3, filed_kind = ?4, filed_key = ?5 \
         WHERE playlist_id = ?1 AND source_song_id = ?2 AND followed_up_at IS NULL";
    /// Nothing proved playlist `?1`'s source song `?2`'s album: look again
    /// at `?3`.
    pub(super) LOOK_AGAIN_SOURCE_SONG = "UPDATE catalog_playlist_source_songs \
         SET looks = looks + 1, look_again_at = ?3 WHERE playlist_id = ?1 \
         AND source_song_id = ?2 AND followed_up_at IS NULL";
    /// What a link pass follows: the library's catalog revision, which
    /// every change to its albums and tracks moves, and the latest change
    /// to any playlist, which adding entries moves.
    pub(super) LINK_MARK = "SELECT COALESCE((SELECT value FROM library_catalog_revision \
         WHERE singleton = 1), 0) AS catalog_revision, \
         COALESCE((SELECT MAX(updated_at) FROM catalog_playlists), 0) AS playlists_changed";
    /// Where the library and the playlists stood at a link pass.
    pub(super) row LinkMark for [LINK_MARK] {
        catalog_revision: i64,
        playlists_changed: i64,
    }
    /// The people the caller's playlist `?2` is shared with, first shared
    /// first: user id, display name and whether they may edit.
    /// A member whose person did not choose their display name shows as
    /// "No display name".
    pub(super) MEMBERS = "SELECT u.id AS user_id, CASE WHEN "
        + (listed_user!("u"))
        + " THEN u.display_name ELSE 'No display name' END AS display_name, \
         m.can_edit AS can_edit FROM catalog_playlist_members m \
         JOIN auth_users u ON u.id = m.user_id WHERE m.playlist_id = ?2 \
         AND EXISTS (SELECT 1 FROM catalog_playlists p WHERE p.id = ?2 AND " + OWNED + ") \
         ORDER BY m.added_at, u.id";
    /// One person a playlist is shared with.
    pub(super) row MemberColumns for [MEMBERS] {
        user_id: String,
        display_name: String,
        can_edit: bool,
    }
    /// How many of the user ids in the JSON array `?1` name a user the
    /// user directory lists, or one already sharing playlist `?2`, who
    /// stays whether or not they chose a display name.
    pub(super) KNOWN_USERS = "SELECT COUNT(*) FROM auth_users u \
         WHERE u.id IN (SELECT value FROM json_each(?1)) AND (" + (listed_user!("u"))
        + " OR EXISTS (SELECT 1 FROM catalog_playlist_members m \
         WHERE m.playlist_id = ?2 AND m.user_id = u.id))";
    /// Unshare playlist `?1` from everyone not in the JSON array `?2`.
    pub(super) DROP_MEMBERS = "DELETE FROM catalog_playlist_members \
         WHERE playlist_id = ?1 AND user_id NOT IN (SELECT value FROM json_each(?2))";
    /// Share playlist `?1` with user `?2` at `?3`, milliseconds, who may
    /// edit when `?4`; one already sharing it keeps when they were added.
    pub(super) ADD_MEMBER = "INSERT INTO catalog_playlist_members (playlist_id, user_id, added_at, \
         can_edit) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT DO UPDATE SET can_edit = excluded.can_edit";
    /// Take user `?2` off playlist `?1`.
    pub(super) LEAVE = "DELETE FROM catalog_playlist_members WHERE playlist_id = ?1 AND user_id = ?2";
    /// User `?1`'s playlist folders, in their order: placed first by
    /// `sort_order`, then by name.
    pub(super) FOLDERS = "SELECT id, name, parent_id, sort_order FROM catalog_playlist_folders \
         WHERE user_id = ?1 ORDER BY sort_order IS NULL, sort_order, name, id";
    /// One playlist folder.
    pub(super) row FolderColumns for [FOLDERS] {
        id: String,
        name: String,
        parent_id: Option<String>,
        sort_order: Option<i64>,
    }
    /// User `?1`'s placements of the playlists they may still read: a
    /// placement of one they can no longer read is not shown.
    pub(super) PLACEMENTS = "SELECT pl.playlist_id AS playlist_id, pl.folder_id AS folder_id, \
         pl.sort_order AS sort_order FROM catalog_playlist_placements pl \
         JOIN catalog_playlists p ON p.id = pl.playlist_id \
         WHERE pl.user_id = ?1 AND " + READABLE + " \
         ORDER BY pl.sort_order IS NULL, pl.sort_order, pl.placed_at, pl.playlist_id";
    /// One placement of a playlist in a folder, or at the top.
    pub(super) row PlacementColumns for [PLACEMENTS] {
        playlist_id: String,
        folder_id: Option<String>,
        sort_order: Option<i64>,
    }
    /// Whether folder `?2` is user `?1`'s.
    pub(super) OWN_FOLDER = "SELECT EXISTS (SELECT 1 FROM catalog_playlist_folders \
         WHERE id = ?2 AND user_id = ?1)";
    /// Whether user `?1` may read playlist `?2`.
    pub(super) READABLE_PLAYLIST = "SELECT EXISTS (SELECT 1 FROM catalog_playlists p \
         WHERE p.id = ?2 AND " + READABLE + ")";
    /// One past the highest `sort_order` among user `?1`'s items in folder
    /// `?2` (the top when NULL), folders and placements alike.
    pub(super) NEXT_SORT_ORDER = "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM ( \
         SELECT sort_order FROM catalog_playlist_folders WHERE user_id = ?1 AND parent_id IS ?2 \
         UNION ALL SELECT sort_order FROM catalog_playlist_placements \
         WHERE user_id = ?1 AND folder_id IS ?2)";
    /// Make folder `?1` for user `?2`, in folder `?3` (the top when NULL),
    /// named `?4`, at `?5` among its siblings, made at `?6`, milliseconds.
    pub(super) INSERT_FOLDER = "INSERT INTO catalog_playlist_folders \
         (id, user_id, parent_id, name, sort_order, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    /// Rename user `?1`'s folder `?2` to `?3`.
    pub(super) RENAME_FOLDER = "UPDATE catalog_playlist_folders SET name = ?3 \
         WHERE id = ?2 AND user_id = ?1";
    /// Move user `?1`'s folder `?2` into folder `?3` (the top when NULL).
    pub(super) MOVE_FOLDER = "UPDATE catalog_playlist_folders SET parent_id = ?3 \
         WHERE id = ?2 AND user_id = ?1";
    /// Whether folder `?1` is folder `?2` or one of the folders holding it:
    /// moving `?1` into `?2` would put it inside itself.
    pub(super) FOLDER_HOLDS = "WITH RECURSIVE up(id) AS (SELECT ?2 \
         UNION SELECT f.parent_id FROM catalog_playlist_folders f JOIN up ON f.id = up.id \
         WHERE f.parent_id IS NOT NULL) SELECT EXISTS (SELECT 1 FROM up WHERE id = ?1)";
    /// Give user `?1`'s folder `?2`'s child folders its own parent.
    pub(super) LIFT_CHILD_FOLDERS = "UPDATE catalog_playlist_folders SET parent_id = \
         (SELECT parent_id FROM catalog_playlist_folders WHERE id = ?2) \
         WHERE parent_id = ?2 AND user_id = ?1";
    /// Delete user `?1`'s folder `?2`; its placements go with it.
    pub(super) DELETE_FOLDER = "DELETE FROM catalog_playlist_folders WHERE id = ?2 AND user_id = ?1";
    /// Place user `?1`'s playlist `?2` in folder `?3` (the top when NULL) at
    /// `?4`, placed at `?5`, milliseconds.
    pub(super) PLACE = "INSERT INTO catalog_playlist_placements \
         (user_id, playlist_id, folder_id, sort_order, placed_at) VALUES (?1, ?2, ?3, ?4, ?5)";
    /// The place of user `?1`'s playlist `?2` in folder `?3`, when it is
    /// there.
    pub(super) OWN_PLACEMENT = "SELECT sort_order FROM catalog_playlist_placements \
         WHERE user_id = ?1 AND playlist_id = ?2 AND folder_id IS ?3";
    /// Take user `?1`'s playlist `?2` out of every folder.
    pub(super) UNPLACE_ALL = "DELETE FROM catalog_playlist_placements \
         WHERE user_id = ?1 AND playlist_id = ?2";
    /// Store or replace one playlist's uploaded cover.
    pub(super) UPSERT_COVER = "INSERT INTO catalog_playlist_covers (playlist_id, content_type, image, \
         updated_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (playlist_id) DO UPDATE SET \
         content_type = excluded.content_type, image = excluded.image, \
         updated_at = excluded.updated_at";
    /// Delete one playlist's uploaded cover.
    pub(super) DELETE_COVER = "DELETE FROM catalog_playlist_covers WHERE playlist_id = ?1";

    /// The entries of playlist `?2`, which the caller may read, in order,
    /// each with its live local file's album artist and path relative to
    /// its library root. A removed file reads as no file.
    pub(super) EXPORT_ENTRIES = "SELECT pt.track_name, pt.artist_name, pt.album_name, \
         t.album_artist_name, pt.duration_ms, t.relative_path \
         FROM catalog_playlist_tracks pt \
         LEFT JOIN local_tracks t ON t.id = pt.library_file_id AND "
        + (crate::local::sql::LIVE_TRACK)
        + " WHERE pt.playlist_id = (SELECT p.id FROM catalog_playlists p WHERE p.id = ?2 AND "
        + READABLE + ") ORDER BY pt.position";
    /// One playlist entry as an export lists it.
    pub(crate) row PlaylistExportRow for [EXPORT_ENTRIES] {
        track_name: String,
        artist_name: String,
        album_name: String,
        album_artist_name: Option<String>,
        duration_ms: Option<i64>,
        relative_path: Option<String>,
    }

    /// A user's favorites, of one kind `?2` or every kind, newest first.
    pub(super) FAVORITES = "SELECT f.item_id AS item_id, \
         n.display_name AS display_name, f.created_at / 1000.0 AS created_at \
         FROM catalog_user_favorites f LEFT JOIN catalog_user_favorite_names n \
         ON n.user_id = f.user_id AND n.item_kind = f.item_kind AND n.item_id = f.item_id \
         WHERE f.user_id = ?1 AND (?2 IS NULL OR f.item_kind = ?2) \
         ORDER BY f.created_at DESC, f.item_kind, f.item_id";
    pub(super) row FavoriteColumns for [FAVORITES] {
        item_id: String,
        display_name: Option<String>,
        created_at: f64,
    }
    /// When each of some items was favorited: item id, then the time.
    family STARRED_AT = starred_at;
    pub(super) row Starred for family [starred_at] {
        item_id: String,
        created_at: Millis,
    }
    /// Favorite one item; an existing row keeps its date.
    pub(super) ADD_FAVORITE = "INSERT INTO catalog_user_favorites \
         (user_id, item_kind, item_id, created_at) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (user_id, item_kind, item_id) DO NOTHING";
    /// Save or replace the name shown for one favorite.
    pub(super) NAME_FAVORITE = "INSERT INTO catalog_user_favorite_names \
         (user_id, item_kind, item_id, display_name) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (user_id, item_kind, item_id) DO UPDATE SET \
         display_name = excluded.display_name";
    /// Delete the name saved for one favorite.
    pub(super) UNNAME_FAVORITE = "DELETE FROM catalog_user_favorite_names \
         WHERE user_id = ?1 AND item_kind = ?2 AND item_id = ?3";
    /// Unfavorite one item.
    pub(super) REMOVE_FAVORITE = "DELETE FROM catalog_user_favorites \
         WHERE user_id = ?1 AND item_kind = ?2 AND item_id = ?3";

    /// Clear a user's rating of one item.
    pub(super) CLEAR_RATING = "DELETE FROM catalog_user_ratings \
         WHERE user_id = ?1 AND item_kind = ?2 AND item_id = ?3";
    /// Set a user's rating of one item.
    pub(super) SET_RATING = "INSERT INTO catalog_user_ratings \
         (user_id, item_kind, item_id, rating, rated_at) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (user_id, item_kind, item_id) DO UPDATE SET \
         rating = excluded.rating, rated_at = excluded.rated_at";
    pub(super) RECORDING_RATINGS_ENABLED = "SELECT EXISTS (SELECT 1 FROM catalog_recording_rating_modes WHERE user_id = ?1)";
    pub(super) ENABLE_RECORDING_RATINGS = "INSERT OR IGNORE INTO catalog_recording_rating_modes (user_id) VALUES (?1)";
    pub(super) DISABLE_RECORDING_RATINGS = "DELETE FROM catalog_recording_rating_modes WHERE user_id = ?1";
    pub(super) SET_RECORDING_RATING = "INSERT INTO catalog_recording_ratings \
        (user_id, recording_mbid, rating, rated_at) VALUES (?1, ?2, ?3, ?4) \
        ON CONFLICT (user_id, recording_mbid) DO UPDATE SET rating = excluded.rating, rated_at = excluded.rated_at";
    /// The ids of one kind a user rated, highest first, then the most
    /// recently rated.
    pub(super) RATED_IDS = "SELECT item_id FROM catalog_user_ratings \
         WHERE user_id = ?1 AND item_kind = ?2 ORDER BY rating DESC, rated_at DESC, item_id";

    /// One follow with its follower and approval verdict.
    fragment FOLLOW_SELECT = "SELECT f.user_id AS user_id, \
         COALESCE(u.username_display, u.username, u.display_name, f.user_id) AS user_name, \
         COALESCE(u.role, 'user') AS user_role, f.artist_mbid AS artist_mbid, \
         f.artist_name AS artist_name, f.auto_download AS auto_download, \
         a.state AS approval_state, a.requested_at / 1000.0 AS requested_at, \
         f.followed_at / 1000.0 AS followed_at, f.updated_at / 1000.0 AS updated_at \
         FROM acquire_followed_artists f \
         LEFT JOIN auth_users u ON u.id = f.user_id \
         LEFT JOIN auto_download_approvals a \
         ON a.user_id = f.user_id AND a.artist_mbid_lower = f.artist_mbid_lower";
    /// User `?1`'s follow of lowercased artist `?2`.
    pub(super) FOLLOW = FOLLOW_SELECT + " WHERE f.user_id = ?1 AND f.artist_mbid_lower = ?2";
    /// A user's follows, newest first.
    pub(super) FOLLOWS = FOLLOW_SELECT
        + " WHERE f.user_id = ?1 ORDER BY f.followed_at DESC, f.artist_mbid_lower";
    pub(super) row FollowColumns for [FOLLOW, FOLLOWS] {
        user_id: String,
        user_name: String,
        user_role: String,
        artist_mbid: String,
        artist_name: String,
        auto_download: bool,
        approval_state: Option<String>,
        requested_at: Option<f64>,
        followed_at: f64,
        updated_at: f64,
    }
    /// The albums that own the feed row `n`'s release group.
    fragment OWNERS = (owns_group!("= +n.release_group_mbid_lower"));
    /// How many release sightings a filter matches.
    family RELEASE_COUNT = release_count;
    /// One page of release sightings, in `ReleaseRow`'s mapper order.
    family RELEASE_PAGE = release_page;
    /// Releases not yet owned, already out on or before `?2` (`YYYY-MM-DD`,
    /// or undated), and either discovered after user `?1`'s seen marker or
    /// released on a day after that marker.
    pub(super) UNSEEN_RELEASES = "SELECT COUNT(*) FROM acquire_new_release_feed n \
         JOIN acquire_followed_artists f \
         ON f.artist_mbid_lower = n.artist_mbid_lower AND f.user_id = ?1 \
         LEFT JOIN catalog_new_release_seen_marks s ON s.user_id = ?1 \
         WHERE NOT EXISTS (" + OWNERS + ") \
         AND (n.first_release_date IS NULL OR n.first_release_date <= ?2) \
         AND (n.discovered_at > COALESCE(s.seen_at, 0) \
              OR (s.seen_at IS NOT NULL \
                  AND n.first_release_date > date(s.seen_at / 1000, 'unixepoch')))";
    /// Move a user's seen marker.
    pub(super) MARK_SEEN = "INSERT INTO catalog_new_release_seen_marks (user_id, seen_at) \
         VALUES (?1, ?2) ON CONFLICT (user_id) DO UPDATE SET seen_at = excluded.seen_at";

    /// Mark the tracks of one scope `?3` played or unplayed for user `?1`
    /// at `?2`, milliseconds.
    family MARK_PLAY = mark_play;
}

/// `?, ?, ...` placeholders for an IN-list.
fn marks(len: ListLen) -> String {
    vec!["?"; len.get()].join(", ")
}

/// `STARRED_AT`: the user, the kind, then the ids.
pub(super) fn starred_at(ids: ListLen) -> String {
    format!(
        "SELECT item_id, created_at FROM catalog_user_favorites \
         WHERE user_id = ? AND item_kind = ? AND item_id IN ({})",
        marks(ids)
    )
}

/// The rows a release list reads. The user binds first, then with `since`
/// a `from..=to` date range (`YYYY-MM-DD`) and a discovery time: a release
/// dated within the range or, undated, discovered at or after the time.
fn release_from(owned_too: bool, since: bool) -> String {
    let mut from = "FROM acquire_new_release_feed n JOIN acquire_followed_artists f \
         ON f.artist_mbid_lower = n.artist_mbid_lower AND f.user_id = ? WHERE 1 = 1"
        .to_owned();
    if !owned_too {
        from.push_str(&format!(" AND NOT EXISTS ({OWNERS})"));
    }
    if since {
        from.push_str(
            " AND ((n.first_release_date >= ? AND n.first_release_date <= ?) \
             OR (n.first_release_date IS NULL AND n.discovered_at >= ?))",
        );
    }
    from
}

/// `RELEASE_COUNT`.
pub(super) fn release_count(owned_too: bool, since: bool) -> String {
    format!("SELECT COUNT(*) {}", release_from(owned_too, since))
}

/// `RELEASE_PAGE`: the binds of [`release_from`], then limit and offset.
pub(super) fn release_page(owned_too: bool, since: bool) -> String {
    format!(
        "SELECT n.release_group_mbid, n.title, n.artist_name, f.artist_mbid, n.primary_type, \
         n.first_release_date, EXISTS ({OWNERS}) \
         {} ORDER BY n.first_release_date DESC, n.discovered_at DESC LIMIT ? OFFSET ?",
        release_from(owned_too, since)
    )
}

droppedneedle_kernel::sql_choice! {
    /// What a played or unplayed mark covers.
    pub(super) enum MarkTracks {
        /// One track row.
        Track,
        /// Every track row of an album, apart from the missing rows that
        /// continued into another track.
        Album,
        /// The streamable tracks on the albums an artist leads.
        AlbumArtist,
    }
}

/// `MARK_PLAY`: played keeps an earlier unplayed mark; unplayed clears
/// the played one.
pub(super) fn mark_play(tracks: MarkTracks, played: bool) -> String {
    let tracks = match tracks {
        MarkTracks::Track => "SELECT id FROM local_tracks WHERE id = ?3",
        MarkTracks::Album => {
            "SELECT id FROM local_tracks WHERE local_album_id = ?3 \
             AND id NOT IN (SELECT alias FROM local_track_aliases)"
        }
        MarkTracks::AlbumArtist => {
            "SELECT t.id FROM ( \
             SELECT la.id AS id FROM local_albums la WHERE la.album_artist_id = ?3 \
             UNION \
             SELECT laa.local_album_id AS id FROM local_album_artists laa \
             WHERE laa.local_artist_id = ?3) owned \
             JOIN local_albums a ON a.id = owned.id \
             JOIN local_tracks t ON t.local_album_id = a.id \
             WHERE +t.availability = 'indexed' AND +a.retired_into_album_id IS NULL"
        }
    };
    let (values, update) = if played {
        ("?2, NULL", "marked_played_at = excluded.marked_played_at")
    } else {
        (
            "NULL, ?2",
            "marked_unplayed_at = excluded.marked_unplayed_at, marked_played_at = NULL",
        )
    };
    format!(
        "INSERT INTO catalog_user_play_marks \
         (user_id, local_track_id, marked_played_at, marked_unplayed_at) \
         SELECT ?1, id, {values} FROM ({tracks}) WHERE true \
         ON CONFLICT (user_id, local_track_id) DO UPDATE SET {update}"
    )
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    fn explain(conn: &rusqlite::Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> String {
        let plan_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&plan_sql).unwrap();
        stmt.query_map(params, |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    }

    #[tokio::test]
    async fn list_covers_and_membership_do_not_scan_all_playlist_tracks() {
        let dir =
            std::env::temp_dir().join(format!("dn-collections-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("collections-plan.db");
        droppedneedle_kernel::db::migrate::migrate_file(
            &path,
            &droppedneedle_kernel::schema::CHAIN,
        )
        .unwrap();
        let runtime = droppedneedle_kernel::db::factory::open_runtime(
            &droppedneedle_kernel::db::factory::DbConfig::new(
                &path,
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
        )
        .await
        .unwrap();
        let (
            covers_plan,
            playlist_covers_plan,
            tracks_readable_plan,
            membership_plan,
            mark_artist_plan,
        ) = runtime
            .db()
            .read("test.plan.collections", |conn| {
                let covers = explain(conn, LIST_COVERS.text(), &[&"u1", &4_i64]);
                let playlist_covers = explain(conn, PLAYLIST_COVERS.text(), &[&"pl1", &4_i64]);
                let tracks_readable = explain(conn, TRACKS_READABLE.text(), &[&"u1", &"pl1"]);
                let membership = explain(
                    conn,
                    MEMBERSHIP.text(),
                    &[&"u1", &r#"[["Song","Artist","Album"]]"#],
                );
                let mark_artist = explain(
                    conn,
                    &mark_play(MarkTracks::AlbumArtist, true),
                    &[&"u1", &1000_i64, &"a1"],
                );
                Ok::<_, droppedneedle_kernel::db::DbError>((
                    covers,
                    playlist_covers,
                    tracks_readable,
                    membership,
                    mark_artist,
                ))
            })
            .await
            .unwrap();
        for (name, plan) in [
            ("LIST_COVERS", &covers_plan),
            ("PLAYLIST_COVERS", &playlist_covers_plan),
            ("TRACKS_READABLE", &tracks_readable_plan),
        ] {
            assert!(
                !plan.contains("CORRELATED SCALAR SUBQUERY"),
                "{name} must not run correlated scalar subqueries:\n{plan}"
            );
            for forbidden in [
                "SCAN catalog_playlist_tracks",
                "SCAN t",
                "SCAN local_tracks",
                "SCAN lt",
                "SCAN local_albums",
                "SCAN la",
                "SCAN local_album_artwork",
                "SCAN lw",
                "SCAN local_album_external_identities",
                "SCAN lae",
            ] {
                assert!(
                    !plan.contains(forbidden),
                    "{name} must stay index-driven without `{forbidden}`:\n{plan}"
                );
            }
        }
        assert!(
            !membership_plan.contains("SCAN t")
                && !membership_plan.contains("SCAN catalog_playlist_tracks"),
            "MEMBERSHIP must drive catalog_playlist_tracks by readable playlist_id:\n{membership_plan}"
        );
        assert!(
            !mark_artist_plan.contains("SCAN local_tracks")
                && !mark_artist_plan.contains("SCAN t")
                && !mark_artist_plan.contains("SCAN local_albums")
                && !mark_artist_plan.contains("SCAN a")
                && !mark_artist_plan.contains("SCAN la")
                && !mark_artist_plan.contains("SCAN laa"),
            "mark_play(AlbumArtist) must stay index-driven without scanning albums or tracks:\n{mark_artist_plan}"
        );
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
