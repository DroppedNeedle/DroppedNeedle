//! The statements of one person's aggregates: formats, genres,
//! decades, stats, favourite counts and an artist's album counts.

use droppedneedle_library::{member_rows, view_sees_album, view_whole_not_in_album};

use super::super::artists::sql::{ViewCountKind, view_counts_cte};
use super::super::sql::{
    ViewEmptiedLead, ViewLead, ViewOffsetLead, ViewRule, ViewTally, ViewWalkRule,
};
use crate::local::sql::{
    ALBUM_FORMAT_COUNTS, ALBUM_RELEASE_KEY, ALBUM_RELEASE_YEAR, APPEARANCE_FILTER, DECADES,
    FAVORITE_ALBUMS, FAVORITE_ARTISTS, FAVORITE_TRACKS, GENRES, LIVE_TRACK, musicbrainz,
    owned_album, owned_album_indexed, track_codec,
};

droppedneedle_kernel::sql! {
    /// Combined single-pass left-out stats delta (removed albums, emptied
    /// artists, and per-format track counts & bytes) sharing one `view_albums` CTE.
    family VIEW_STATS_DELTA = view_stats_delta;
    /// One row of [`VIEW_STATS_DELTA`]: `format = None` carries `(removed_albums,
    /// emptied_artists)`, `format = Some(fmt)` carries `(tracks, bytes)`.
    pub(in crate::local::view) row StatsDeltaRow for family [view_stats_delta] {
        format: Option<String>,
        first: i64,
        second: i64,
    }
    /// Albums per primary format, most first.
    family VIEW_ALBUM_FORMATS = view_album_formats;
    /// Genres by track count, name tiebreak.
    family VIEW_GENRES = view_genres;
    /// Streamable tracks and their bytes per file format.
    family VIEW_TRACK_FORMATS = view_track_formats;
    /// Owned albums per decade, oldest first.
    family VIEW_DECADES = view_decades;
    /// The newest album of a decade with art of its own, or with a
    /// release group to ask for one.
    family VIEW_DECADE_COVER = view_decade_cover;
    /// The person's (bound three times) favourites per kind, counted as
    /// their Favourites lists count them: listed albums, streamable tracks
    /// and listed artists, each the rule keeps.
    family VIEW_FAVORITE_COUNTS = view_favorite_counts;
    /// Same as [`VIEW_FAVORITE_COUNTS`] for small `Members`/`Removed` views
    /// (`<= 300` albums), materializing the small album set once instead of
    /// probing every favorited artist's catalog albums.
    family VIEW_FAVORITE_COUNTS_SMALL = view_favorite_counts_small;
    /// How many listed albums an artist leads: that page's binds, -1 last.
    family VIEW_LED_ALBUM_COUNT = view_led_album_count;
    /// How many albums an artist appears on: that page's binds, -1 last.
    family VIEW_APPEARANCE_COUNT = view_appearance_count;
}

/// Combined single-pass left-out stats delta sharing one `MATERIALIZED view_albums`
/// CTE for removed/rest album count, emptied artist count, and per-format track
/// counts & bytes.
pub(crate) fn view_stats_delta(lead: ViewEmptiedLead) -> String {
    format!(
        "WITH {} \
         SELECT NULL AS format, \
                (SELECT COUNT(*) FROM view_albums) AS first, \
                (SELECT COUNT(*) FROM view_counts v \
                 CROSS JOIN library_artist_counts c ON c.local_artist_id = v.artist_id \
                 WHERE c.album_count <= v.album_count \
                   AND c.appearance_count <= v.appearance_count) AS second \
         UNION ALL \
         SELECT LOWER({}) AS format, COUNT(*) AS first, \
                COALESCE(SUM(t.file_size_bytes), 0) AS second \
         FROM view_albums va \
         CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
           ON t.local_album_id = va.id \
         WHERE t.availability = 'indexed' GROUP BY 1",
        view_counts_cte(lead.lead(), false, false, ViewCountKind::Both),
        track_codec!("t"),
    )
}

/// Albums per primary format, as `ALBUM_FORMAT_COUNTS`. Skips `ORDER BY` on
/// complement leads (`Removed`/`RestAlbums`) because `subtract_tallies` sorts.
pub(crate) fn view_album_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return ALBUM_FORMAT_COUNTS.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    let order = if matches!(tally, ViewTally::Removed | ViewTally::RestAlbums) {
        ""
    } else {
        " ORDER BY 2 DESC, 1"
    };
    format!(
        "SELECT a.primary_format AS format, COUNT(*) AS albums FROM {from} \
         WHERE {} AND a.primary_format IS NOT NULL{clause} GROUP BY 1{order}",
        owned_album!("a"),
    )
}

/// Album-first tracks source for tally queries (`Members|Removed` join
/// `local_albums` once per album instead of re-checking retirement per track).
pub(in crate::local::view) fn tally_tracks_from(tally: ViewTally) -> (String, String) {
    match tally {
        ViewTally::Members | ViewTally::Removed => {
            let (albums_from, clause) = tally.lead().albums();
            (
                format!(
                    "{albums_from} CROSS JOIN local_tracks t \
                     INDEXED BY idx_local_tracks_album_availability ON t.local_album_id = a.id"
                ),
                format!(
                    "{} AND t.availability = 'indexed'{clause}",
                    owned_album!("a")
                ),
            )
        }
        // `RestAlbums` and `Nobody` already filter `va` through `owned_album!`.
        ViewTally::RestAlbums | ViewTally::Nobody => {
            let (from, clause) = tally.lead().tracks();
            (
                from.to_owned(),
                format!("t.availability = 'indexed'{clause}"),
            )
        }
        ViewTally::Everything => unreachable!(),
    }
}

/// Genres with their tracks and albums, as `GENRES`.
pub(crate) fn view_genres(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return GENRES.text().to_owned();
    }
    let (from, where_clause) = tally_tracks_from(tally);
    format!(
        "SELECT g.folded_name AS folded_name, MIN(g.name) AS name, COUNT(*) AS track_count, \
         COUNT(DISTINCT t.local_album_id) AS album_count \
         FROM {from} CROSS JOIN local_track_genres g ON g.local_track_id = t.id \
         WHERE {where_clause} GROUP BY g.folded_name ORDER BY track_count DESC, name ASC"
    )
}

/// Streamable tracks and their bytes per format, under the names
/// `catalog_track_format_stats` keeps everyone's by.
pub(crate) fn view_track_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return "SELECT file_format AS format, indexed_tracks AS tracks, indexed_bytes AS bytes \
                FROM catalog_track_format_stats WHERE indexed_tracks > 0"
            .to_owned();
    }
    let (from, where_clause) = tally_tracks_from(tally);
    format!(
        "SELECT LOWER({}) AS format, COUNT(*) AS tracks, \
         COALESCE(SUM(t.file_size_bytes), 0) AS bytes \
         FROM {from} WHERE {where_clause} GROUP BY 1",
        track_codec!("t"),
    )
}

/// Owned albums per decade, as `DECADES`.
pub(crate) fn view_decades(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return DECADES.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    format!(
        "SELECT ({ALBUM_RELEASE_YEAR} / 10 * 10) AS decade, COUNT(*) AS album_count FROM {from} \
         WHERE {} AND {ALBUM_RELEASE_KEY} > ''{clause} GROUP BY decade ORDER BY decade ASC",
        owned_album!("a"),
    )
}

/// The decade `[?, ?)`'s newest album with a folder image or an embedded
/// picture, or with `linked` one with a release group. On `Walk`, gates the
/// view check behind `EXISTS (art)` so albums without art never probe
/// `library_user_albums`.
pub(crate) fn view_decade_cover(lead: ViewLead, linked: bool) -> String {
    let art = if linked {
        concat!(
            "SELECT 1 FROM local_album_external_identities ae WHERE ae.local_album_id = a.id AND ",
            musicbrainz!("ae"),
            " AND trim(ae.release_group_mbid) != ''"
        )
    } else {
        "SELECT 1 FROM local_album_artwork w \
         WHERE w.local_album_id = a.id AND w.source IN ('folder', 'embedded')"
    };
    if lead == ViewLead::Walk {
        return format!(
            "SELECT a.id FROM local_albums a WHERE {} \
             AND {ALBUM_RELEASE_KEY} >= printf('%04d', ?) AND {ALBUM_RELEASE_KEY} < printf('%04d', ?) \
             AND CASE WHEN EXISTS ({art}) THEN {} ELSE 0 END \
             ORDER BY {ALBUM_RELEASE_KEY} DESC, a.created_at DESC, a.id DESC LIMIT 1",
            owned_album_indexed!("a"),
            view_sees_album!("a", "id"),
        );
    }
    let (from, clause) = lead.albums();
    format!(
        "SELECT a.id FROM {from} WHERE {} \
         AND {ALBUM_RELEASE_KEY} >= printf('%04d', ?) AND {ALBUM_RELEASE_KEY} < printf('%04d', ?) \
         AND EXISTS ({art}){clause} \
         ORDER BY {ALBUM_RELEASE_KEY} DESC, a.created_at DESC, a.id DESC LIMIT 1",
        owned_album!("a"),
    )
}

/// [`VIEW_FAVORITE_COUNTS`] for the mode-split rule. Few-removal whole views
/// (`WalkWholeNotIn`) materialize the small partial-index hidden set once and
/// probe it across all three arms; `WalkOwn` joins `library_user_albums`
/// directly on albums/tracks to avoid correlated subquery overhead; other
/// narrowed rules evaluate the view rule before `local_albums` checks and join
/// `library_artist_counts` directly (it already excludes retired artists).
pub(crate) fn view_favorite_counts(rule: ViewWalkRule) -> String {
    if rule == ViewWalkRule::WalkWholeNotIn {
        let hidden_subquery = view_whole_not_in_album!("@", "id");
        let hidden_select = hidden_subquery
            .strip_prefix("@.id NOT IN (")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(hidden_subquery);
        let leads_hidden = format!(
            "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = s.local_artist_id \
              AND {} AND la.id NOT IN (SELECT id FROM hidden)) \
              OR EXISTS (SELECT 1 FROM local_album_artists laa \
              JOIN local_albums lb ON lb.id = laa.local_album_id \
              WHERE laa.local_artist_id = s.local_artist_id \
              AND lb.album_artist_id != s.local_artist_id AND {} \
              AND lb.id NOT IN (SELECT id FROM hidden)))",
            owned_album_indexed!("la"),
            owned_album!("lb"),
        );
        let appears_hidden = "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
              WHERE pa.local_artist_id = s.local_artist_id AND pa.appearance = 1 \
              AND pa.local_album_id NOT IN (SELECT id FROM hidden))";
        return format!(
            "WITH hidden(id) AS MATERIALIZED ({hidden_select}) \
             SELECT 'album' AS kind, COUNT(*) AS total FROM {FAVORITE_ALBUMS} \
             WHERE {} AND fav.item_id NOT IN (SELECT id FROM hidden) \
             UNION ALL SELECT 'track', COUNT(*) FROM {FAVORITE_TRACKS} \
             CROSS JOIN local_albums ta ON ta.id = t.local_album_id \
             WHERE t.availability = 'indexed' AND t.local_album_id NOT IN (SELECT id FROM hidden) \
               AND ta.retired_into_album_id IS NULL \
             UNION ALL SELECT 'artist', COUNT(*) FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
               AND ((s.album_count > 0 AND {leads_hidden}) \
                 OR (s.appearance_count > 0 AND {appears_hidden}))",
            owned_album!("a"),
        );
    }
    let artist_arm = match rule {
        ViewWalkRule::Everything => "FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist'"
            .to_owned(),
        ViewWalkRule::WalkOwn => format!(
            "FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
               AND ((s.album_count > 0 AND ( \
                 EXISTS (SELECT 1 FROM local_albums la \
                   CROSS JOIN library_user_albums vm ON vm.local_album_id = la.id AND {} \
                   WHERE la.album_artist_id = s.local_artist_id AND {}) \
                 OR EXISTS (SELECT 1 FROM local_album_artists laa \
                   CROSS JOIN library_user_albums vm ON vm.local_album_id = laa.local_album_id AND {} \
                   CROSS JOIN local_albums lb ON lb.id = laa.local_album_id \
                   WHERE laa.local_artist_id = s.local_artist_id \
                     AND lb.album_artist_id != s.local_artist_id AND {}) \
               )) OR (s.appearance_count > 0 AND EXISTS ( \
                 SELECT 1 FROM library_artist_album_credits pa \
                   CROSS JOIN library_user_albums vm ON vm.local_album_id = pa.local_album_id AND {} \
                   WHERE pa.local_artist_id = s.local_artist_id AND pa.appearance = 1 \
               )))",
            member_rows!("vm"),
            owned_album_indexed!("la"),
            member_rows!("vm"),
            owned_album!("lb"),
            member_rows!("vm"),
        ),
        _ => format!(
            "FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
               AND ((s.album_count > 0 AND {}) OR (s.appearance_count > 0 AND {}))",
            rule.leads().replace("r.id", "s.local_artist_id"),
            rule.appears().replace("r.id", "s.local_artist_id"),
        ),
    };
    let (album_arm, tracks_arm) = match rule {
        ViewWalkRule::Everything => (
            format!("FROM {FAVORITE_ALBUMS} WHERE 1=1 AND {}", owned_album!("a")),
            format!("FROM {FAVORITE_TRACKS} WHERE {LIVE_TRACK}"),
        ),
        ViewWalkRule::WalkOwn => (
            format!(
                "FROM catalog_user_favorites fav \
                 CROSS JOIN library_user_albums vm ON vm.local_album_id = fav.item_id AND {} \
                 CROSS JOIN local_albums a ON a.id = fav.item_id \
                 WHERE fav.user_id = ? AND fav.item_kind = 'album' AND {}",
                member_rows!("vm"),
                owned_album!("a"),
            ),
            format!(
                "FROM {FAVORITE_TRACKS} \
                 CROSS JOIN library_user_albums vm ON vm.local_album_id = t.local_album_id AND {} \
                 CROSS JOIN local_albums ta ON ta.id = t.local_album_id \
                 WHERE t.availability = 'indexed' AND ta.retired_into_album_id IS NULL",
                member_rows!("vm"),
            ),
        ),
        _ => (
            format!(
                "FROM {FAVORITE_ALBUMS} WHERE 1=1{} AND {}",
                rule.on("fav", "item_id"),
                owned_album!("a"),
            ),
            format!(
                "FROM {FAVORITE_TRACKS} \
                 CROSS JOIN local_albums ta ON ta.id = t.local_album_id \
                 WHERE t.availability = 'indexed'{} AND ta.retired_into_album_id IS NULL",
                rule.on("t", "local_album_id"),
            ),
        ),
    };
    format!(
        "SELECT 'album' AS kind, COUNT(*) AS total {album_arm} \
         UNION ALL SELECT 'track', COUNT(*) {tracks_arm} \
         UNION ALL SELECT 'artist', COUNT(*) {artist_arm}",
    )
}

/// [`VIEW_FAVORITE_COUNTS`] for small `Members` / `Removed` views:
/// materializes the small visible album set once instead of probing every
/// favorited artist's catalog albums (`view_albums` already enforces
/// `owned_album!`, so album/track/artist arms skip redundant catalog checks).
pub(crate) fn view_favorite_counts_small(lead: ViewOffsetLead) -> String {
    let (from, clause) = lead.lead().albums();
    format!(
        "WITH view_albums(id, leader) AS MATERIALIZED ( \
             SELECT a.id, a.album_artist_id FROM {from} WHERE {}{clause} \
         ) \
         SELECT 'album' AS kind, COUNT(*) AS total FROM catalog_user_favorites fav \
         WHERE fav.user_id = ? AND fav.item_kind = 'album' \
           AND fav.item_id IN (SELECT id FROM view_albums) \
         UNION ALL SELECT 'track', COUNT(*) FROM {FAVORITE_TRACKS} \
         WHERE t.availability = 'indexed' AND t.local_album_id IN (SELECT id FROM view_albums) \
         UNION ALL SELECT 'artist', COUNT(*) FROM {FAVORITE_ARTISTS} \
         WHERE r.retired_into_artist_id IS NULL AND r.id IN ( \
             SELECT va.leader FROM view_albums va \
             UNION ALL SELECT laa.local_artist_id FROM view_albums va \
             CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
             UNION ALL SELECT p.local_artist_id FROM view_albums va \
             CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
             WHERE +p.appearance = 1 \
         )",
        owned_album!("a"),
    )
}

/// How many albums [`led_album_page`] lists for the rule.
pub(crate) fn view_led_album_count(rule: ViewRule) -> String {
    format!(
        "SELECT COUNT(*) FROM ( \
         SELECT la.id AS id FROM local_albums la WHERE la.album_artist_id = ? \
         UNION \
         SELECT laa.local_album_id AS id FROM local_album_artists laa \
         WHERE laa.local_artist_id = ?) owned \
         JOIN local_albums a ON a.id = owned.id WHERE {}{}",
        owned_album!("a"),
        rule.on("a.id"),
    )
}

/// How many albums [`appearance_page`] lists for the rule.
pub(crate) fn view_appearance_count(rule: ViewRule) -> String {
    format!(
        "SELECT COUNT(*) FROM local_albums a WHERE {APPEARANCE_FILTER}{}",
        rule.on("a.id"),
    )
}
