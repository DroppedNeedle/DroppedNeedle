//! SQL statements for saved smart playlists and their legacy-shape rating batch summary.

#![allow(unused_parens, clippy::double_parens)]

use crate::collections::sql::preferred_album_cover_expr;
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    fragment SMART_PLAYLIST_COLUMNS = "SELECT id, name, revision, rules_json, sort, sort_order, item_limit FROM catalog_smart_playlists WHERE user_id = ?1";

    pub(super) LIST_SMART = SMART_PLAYLIST_COLUMNS + " ORDER BY name COLLATE NOCASE, id";
    pub(super) GET_SMART = SMART_PLAYLIST_COLUMNS + " AND id = ?2";
    pub(super) UPDATE_SMART = "UPDATE catalog_smart_playlists \
        SET name = ?3, rules_json = ?4, sort = ?5, sort_order = ?6, item_limit = ?7, \
            revision = revision + 1 \
        WHERE user_id = ?1 AND id = ?2 \
        RETURNING id, name, revision, rules_json, sort, sort_order, item_limit";

    pub(super) row SmartPlaylistRow for [LIST_SMART, GET_SMART, UPDATE_SMART] {
        id: String,
        name: String,
        revision: i64,
        rules_json: String,
        sort: String,
        sort_order: String,
        item_limit: Option<i64>,
    }

    pub(super) GET_SMART_REVISION = "SELECT revision FROM catalog_smart_playlists WHERE user_id = ?1 AND id = ?2";
    pub(super) COUNT_SMART = "SELECT COUNT(*) FROM catalog_smart_playlists WHERE user_id = ?1";
    pub(super) INSERT_SMART = "INSERT INTO catalog_smart_playlists \
        (user_id, id, name, rules_json, sort, sort_order, item_limit) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
    pub(super) PRUNE_SMART_CREATES = "DELETE FROM catalog_smart_playlist_creates \
        WHERE user_id = ?1 AND playlist_id IS NULL AND created_at <= ?2";
    pub(super) GET_SMART_CREATE = "SELECT request_hash, playlist_id \
        FROM catalog_smart_playlist_creates \
        WHERE user_id = ?1 AND idempotency_key = ?2";
    pub(super) row SmartCreateRow for [GET_SMART_CREATE] {
        request_hash: String,
        playlist_id: Option<String>,
    }
    pub(super) RECORD_SMART_CREATE = "INSERT INTO catalog_smart_playlist_creates \
        (user_id, idempotency_key, request_hash, playlist_id, created_at) \
        VALUES (?1, ?2, ?3, ?4, ?5)";
    pub(super) DELETE_SMART = "DELETE FROM catalog_smart_playlists WHERE user_id = ?1 AND id = ?2";

    /// Per-rating-tier (`1..=5`) track counts and up to 8 candidate distinct
    /// cover URLs for one listener's rated live tracks, computed in a single
    /// query so legacy-shape rating smart playlists share one pass.
    /// Materializes `rated` starting from `catalog_user_ratings` via
    /// `CROSS JOIN` so fresh databases without `ANALYZE` statistics never scan
    /// `local_tracks`.
    fragment SMART_RATING_SUMMARY_HEAD = "WITH rated AS MATERIALIZED ( \
         SELECT ur.rating AS rating, \
           t.title_folded AS title_folded, \
           t.id AS track_id, "
        + (preferred_album_cover_expr!("a", "w", "ae"))
        + " AS cover_url, \
           a.id AS album_id, \
           CAST(ROUND(t.duration_seconds) AS INTEGER) AS seconds, \
           CASE \
             WHEN w.local_album_id IS NULL AND trim(COALESCE(ae.release_group_mbid, '')) != '' \
               THEN lower(trim(ae.release_group_mbid)) \
             ELSE NULL \
           END AS release_group_mbid \
         FROM catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
         CROSS JOIN local_tracks t ON t.id = ur.item_id AND t.availability = 'indexed' \
         CROSS JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL";
    /// What follows the album's own test.
    fragment SMART_RATING_SUMMARY_TAIL = " LEFT JOIN local_album_artwork w \
           ON w.local_album_id = a.id AND w.source IN ('folder', 'embedded') \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
         WHERE ur.user_id = ?1 AND ur.item_kind = 'track' AND ur.rating BETWEEN 1 AND 5 \
       ), \
       tier_counts AS ( \
         SELECT rating AS tier, COUNT(*) AS cnt, COALESCE(SUM(seconds), 0) AS secs \
         FROM rated GROUP BY rating \
       ), \
       distinct_covers AS ( \
         SELECT rating AS tier, cover_url, release_group_mbid, \
           MIN(album_id) AS album_id, \
           MIN(title_folded || char(1) || track_id) AS sort_key \
         FROM rated WHERE cover_url IS NOT NULL GROUP BY rating, cover_url, release_group_mbid \
       ), \
       top_covers AS ( \
         SELECT tier, cover_url, release_group_mbid, album_id, sort_key, \
           ROW_NUMBER() OVER (PARTITION BY tier ORDER BY sort_key, cover_url) AS rn \
         FROM distinct_covers \
       ) \
       SELECT tier, cnt AS track_count, secs AS seconds, NULL AS cover_url, \
         NULL AS album_id, NULL AS release_group_mbid, '' AS sort_key \
         FROM tier_counts \
       UNION ALL \
       SELECT tier, 0 AS track_count, 0 AS seconds, cover_url, album_id, release_group_mbid, sort_key \
         FROM top_covers WHERE rn <= 8 \
       ORDER BY tier DESC, track_count DESC, sort_key ASC, cover_url ASC";
    /// The rating batch over the person's library.
    family SMART_RATING_SUMMARY = smart_rating_summary;

    pub(super) row SmartRatingSummaryRow for family [smart_rating_summary] {
        tier: u8,
        track_count: i64,
        seconds: i64,
        cover_url: Option<String>,
        album_id: Option<String>,
        release_group_mbid: Option<String>,
        sort_key: String,
    }

    /// Live artists by folded name for `.nsp` imports. Binds one JSON array
    /// of folded names.
    family ARTISTS_BY_FOLDED_NAME = artists_by_folded_name;

    pub(super) row FoldedArtist for family [artists_by_folded_name] {
        folded: String,
        id: String,
        display_name: String,
    }
}

/// `SMART_RATING_SUMMARY`: binds the person.
pub(crate) fn smart_rating_summary(rule: MineRule) -> String {
    rule.text(format!(
        "{SMART_RATING_SUMMARY_HEAD}{}{SMART_RATING_SUMMARY_TAIL}",
        rule.on("a", "id")
    ))
}

/// `ARTISTS_BY_FOLDED_NAME`: live artists matching the folded names on an
/// album or track the reader's library shows.
pub(crate) fn artists_by_folded_name(rule: MineRule) -> String {
    let owned = crate::local::view::sql::owned_artist_kept("a", rule);
    format!(
        "SELECT q.value AS folded, a.id AS id, a.display_name AS display_name \
         FROM json_each(?) q \
         CROSS JOIN local_artists a INDEXED BY idx_local_artists_folded \
             ON a.folded_name = q.value \
         WHERE a.retired_into_artist_id IS NULL AND ({owned} OR EXISTS ( \
             SELECT 1 FROM local_track_artists lta \
             CROSS JOIN local_tracks lt ON lt.id = lta.local_track_id \
             WHERE lta.local_artist_id = a.id AND lt.availability = 'indexed'{} ))",
        rule.on("lt", "local_album_id")
    )
}
