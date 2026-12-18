//! Static `sql!` statements and families for smart album filter rules.
//!
//! Split into `Seeded` (bounded via `LIMIT 5001` probes and joining
//! `FROM seed CROSS JOIN local_albums a ON a.id = seed.album_id` so SQLite
//! never flips join order on an empty database) and `Catalog` (used when no
//! positive seed exists or every positive seed exceeds `SEED_CAP`).
//! `SMART_ALBUM_SEEDED_*` and `ALBUM_SEED_PROBE` stay out of `ALBUM_WALKS`
//! in `persist_schema.rs`.
//!
//! They also serve the lists a person's view narrows: `Catalog` takes a
//! [`ViewLead`], `Seeded` a [`ViewRule`] on the seeds.

use super::super::sql::MatchMode;
use crate::local::sql::{
    ALBUM_FILTER, FAVORITE_ALBUMS, LETTER_BUCKET, SHUFFLE_SEED, after, album_keys, key_at,
    key_columns, order_by,
};
use crate::local::stores::AlbumSort;
use crate::local::view::sql::{ViewLead, ViewRule};

droppedneedle_kernel::sql_choice! {
    /// Positive seed arm for capped album-driver probing (`LIMIT 5001`).
    pub(crate) enum AlbumSeedProbe {
        Favorite,
        Rating,
        Artist,
        Genre,
        Year,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Packs album page dimensions to stay within `sql!`'s 4-parameter builder limit.
    pub(crate) struct SmartAlbumShape {
        pub(crate) mode: MatchMode,
        pub(crate) descending: bool,
        pub(crate) after_cursor: bool,
    }
}

droppedneedle_kernel::sql! {
    /// Covering/indexed probes (`LIMIT 5001`) deciding whether a positive album
    /// rule arm qualifies for `Seeded` (`<= 5,000`) or falls back to `Catalog`.
    family ALBUM_SEED_PROBE = album_seed_probe;

    /// Seeded album CTE (5 positive arms: favourite, rating, artist, genre, year)
    /// plus materialized `residual_rules` and `rule_genre_albums` parsed once per
    /// query so genre exclusion never performs nested correlated track scans.
    /// Binds: `s_fav` (0/1), `user_id`, `s_rating` JSON, `user_id`,
    /// `s_artist` JSON (for primary artist), `s_artist` JSON (for co-credited
    /// artists), `s_genre` JSON, `s_year` JSON, `residual` JSON.
    pub(crate) fragment ALBUM_SEED_WITH = "WITH \
        seed(album_id) AS MATERIALIZED ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE ? = 1 AND fav.user_id = ? AND fav.item_kind = 'album' \
            UNION \
            SELECT ur.item_id \
            FROM json_each(?) rr \
            CROSS JOIN catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
                ON ur.user_id = ? AND ur.item_kind = 'album' \
               AND ur.rating BETWEEN CAST(json_extract(rr.value, '$.n1') AS INTEGER) \
                                 AND CAST(json_extract(rr.value, '$.n2') AS INTEGER) \
            UNION \
            SELECT la.id \
            FROM json_each(?) ar1 \
            CROSS JOIN local_albums la INDEXED BY idx_local_albums_artist_id \
                ON la.album_artist_id = ar1.value \
            UNION \
            SELECT laa.local_album_id \
            FROM json_each(?) ar2 \
            CROSS JOIN local_album_artists laa INDEXED BY idx_local_album_artists_reverse \
                ON laa.local_artist_id = ar2.value \
            UNION \
            SELECT t.local_album_id \
            FROM json_each(?) gn \
            CROSS JOIN local_track_genres g INDEXED BY idx_local_track_genres_folded \
                ON g.folded_name = gn.value \
            CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_id_availability_album \
                ON t.id = g.local_track_id AND t.availability = 'indexed' \
            UNION \
            SELECT ay.id \
            FROM json_each(?) yr \
            CROSS JOIN local_albums ay INDEXED BY idx_local_albums_release_sort_oldest \
                ON COALESCE(ay.release_sort_date, '~') >= json_extract(yr.value, '$.s1') \
               AND COALESCE(ay.release_sort_date, '~') < json_extract(yr.value, '$.s2') \
        ), \
        residual_rules(idx, k, op, n1, n2, s, s2) AS MATERIALIZED ( \
            SELECT \
                rowid, \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER), \
                json_extract(value, '$.s'), \
                json_extract(value, '$.s2') \
            FROM json_each(?) \
        ), \
        rule_genre_albums(rule_idx, album_id) AS MATERIALIZED ( \
            SELECT DISTINCT r.idx, t.local_album_id \
            FROM residual_rules r \
            CROSS JOIN local_track_genres g INDEXED BY idx_local_track_genres_folded \
                ON r.k = 'genre' AND g.folded_name = r.s \
            CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_id_availability_album \
                ON t.id = g.local_track_id AND t.availability = 'indexed' \
        ) ";

    /// Catalog album CTE: materializes `residual_rules` and `rule_genre_albums`
    /// once per query without a seed CTE. Binds: `residual` JSON.
    pub(crate) fragment ALBUM_CATALOG_WITH = "WITH \
        residual_rules(idx, k, op, n1, n2, s, s2) AS MATERIALIZED ( \
            SELECT \
                rowid, \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER), \
                json_extract(value, '$.s'), \
                json_extract(value, '$.s2') \
            FROM json_each(?) \
        ), \
        rule_genre_albums(rule_idx, album_id) AS MATERIALIZED ( \
            SELECT DISTINCT r.idx, t.local_album_id \
            FROM residual_rules r \
            CROSS JOIN local_track_genres g INDEXED BY idx_local_track_genres_folded \
                ON r.k = 'genre' AND g.folded_name = r.s \
            CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_id_availability_album \
                ON t.id = g.local_track_id AND t.availability = 'indexed' \
        ) ";

    /// Residual single-rule predicate over `a` (`local_albums`) and `r`
    /// (`residual_rules`). Binds `user_id` three times (rating unrated,
    /// rating range, favorite).
    pub(crate) fragment ALBUM_RULE_PRED = "CASE r.k \
        WHEN 'rating' THEN CASE \
            WHEN r.op = 'is_unrated' THEN NOT EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'album' AND ur.item_id = a.id \
            ) \
            ELSE EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'album' AND ur.item_id = a.id \
                  AND ur.rating BETWEEN r.n1 AND r.n2 \
            ) \
        END \
        WHEN 'favorite' THEN (EXISTS ( \
            SELECT 1 FROM catalog_user_favorites fav_r \
            WHERE fav_r.user_id = ? AND fav_r.item_kind = 'album' AND fav_r.item_id = a.id \
        ) = r.n1) \
        WHEN 'artist' THEN (( \
            a.album_artist_id = r.s \
            OR EXISTS ( \
                SELECT 1 FROM local_album_artists aa_r \
                WHERE aa_r.local_album_id = a.id AND aa_r.local_artist_id = r.s \
            ) \
        ) = r.n1) \
        WHEN 'genre' THEN (EXISTS ( \
            SELECT 1 FROM rule_genre_albums rga \
            WHERE rga.rule_idx = r.idx AND rga.album_id = a.id \
        ) = r.n1) \
        WHEN 'year' THEN ( \
            COALESCE(a.release_sort_date, '~') >= r.s \
            AND COALESCE(a.release_sort_date, '~') < r.s2 \
        ) \
        ELSE 0 \
    END";

    /// Optional effective-favourites predicate for `Catalog` album queries that
    /// do not already join `FAVORITE_ALBUMS`. Binds `user_id` twice or NULL twice.
    pub(crate) fragment EFFECTIVE_ALBUM_FAV_PRED = " AND (? IS NULL OR EXISTS ( \
        SELECT 1 FROM catalog_user_favorites ef \
        WHERE ef.user_id = ? AND ef.item_kind = 'album' AND ef.item_id = a.id \
    ))";

    family SMART_ALBUM_SEEDED_PAGE = smart_album_seeded_page;
    family SMART_ALBUM_SEEDED_KEY_AT = smart_album_seeded_key_at;
    family SMART_ALBUM_SEEDED_LETTERS = smart_album_seeded_letters;
    family SMART_ALBUM_SEEDED_COUNT = smart_album_seeded_count;

    family SMART_ALBUM_CATALOG_PAGE = smart_album_catalog_page;
    family SMART_ALBUM_CATALOG_KEY_AT = smart_album_catalog_key_at;
    family SMART_ALBUM_CATALOG_LETTERS = smart_album_catalog_letters;
    family SMART_ALBUM_CATALOG_COUNT = smart_album_catalog_count;

    /// Letter counts returned by the smart album letters families.
    pub(crate) row SmartAlbumLetterCount for family [
        smart_album_seeded_letters,
        smart_album_catalog_letters,
    ] {
        letter: i64,
        counted: i64,
    }
}

/// Capped (`LIMIT 5001`) indexed probe for one positive album seed arm.
pub(crate) fn album_seed_probe(probe: AlbumSeedProbe) -> String {
    match probe {
        AlbumSeedProbe::Favorite => "SELECT COUNT(*) FROM ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE fav.user_id = ? AND fav.item_kind = 'album' \
            LIMIT 5001 \
        )"
        .to_owned(),
        AlbumSeedProbe::Rating => "SELECT COUNT(*) FROM ( \
            SELECT ur.item_id \
            FROM catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
            WHERE ur.user_id = ? AND ur.item_kind = 'album' \
              AND ur.rating BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        AlbumSeedProbe::Artist => "SELECT COUNT(*) FROM ( \
            SELECT la.id \
            FROM local_albums la INDEXED BY idx_local_albums_artist_id \
            WHERE la.album_artist_id = ? \
            UNION \
            SELECT laa.local_album_id \
            FROM local_album_artists laa INDEXED BY idx_local_album_artists_reverse \
            WHERE laa.local_artist_id = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        AlbumSeedProbe::Genre => "SELECT COUNT(*) FROM ( \
            SELECT DISTINCT t.local_album_id \
            FROM local_track_genres g INDEXED BY idx_local_track_genres_folded \
            CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_id_availability_album \
                ON t.id = g.local_track_id AND t.availability = 'indexed' \
            WHERE g.folded_name = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        AlbumSeedProbe::Year => "SELECT COUNT(*) FROM ( \
            SELECT ay.id \
            FROM local_albums ay INDEXED BY idx_local_albums_release_sort_oldest \
            WHERE COALESCE(ay.release_sort_date, '~') >= ? \
              AND COALESCE(ay.release_sort_date, '~') < ? \
            LIMIT 5001 \
        )"
        .to_owned(),
    }
}

fn residual_clause(mode: MatchMode) -> String {
    match mode {
        MatchMode::All => format!(
            " AND NOT EXISTS (SELECT 1 FROM residual_rules r WHERE ({ALBUM_RULE_PRED}) IS NOT 1)"
        ),
        MatchMode::Any => format!(
            " AND (NOT EXISTS (SELECT 1 FROM residual_rules) \
             OR EXISTS (SELECT 1 FROM residual_rules r WHERE ({ALBUM_RULE_PRED}) = 1))"
        ),
    }
}

fn seeded_fav_join(sort: AlbumSort) -> &'static str {
    if sort == AlbumSort::Favorited {
        " CROSS JOIN catalog_user_favorites fav \
            ON fav.user_id = ? AND fav.item_kind = 'album' AND fav.item_id = a.id"
    } else {
        ""
    }
}

fn album_server_plays_join(sort: AlbumSort) -> &'static str {
    if sort == AlbumSort::ServerPlays {
        " LEFT JOIN media_server_play_counts server_plays \
            ON server_plays.item_kind = 'album' AND server_plays.item_id = a.id"
    } else {
        ""
    }
}

fn seeded_from(sort: AlbumSort) -> String {
    let fav = seeded_fav_join(sort);
    let seed = if sort == AlbumSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = album_server_plays_join(sort);
    format!("FROM seed CROSS JOIN local_albums a ON a.id = seed.album_id{fav}{seed}{plays}")
}

/// What a catalog statement reads, and the view's part of its `WHERE`.
fn catalog_from(sort: AlbumSort, lead: ViewLead) -> (String, String) {
    let (base, view) = if sort == AlbumSort::Favorited {
        (FAVORITE_ALBUMS, lead.rule().on("a.id"))
    } else {
        lead.albums()
    };
    let seed = if sort == AlbumSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = album_server_plays_join(sort);
    (format!("FROM {base}{seed}{plays}"), view)
}

fn catalog_fav_pred(sort: AlbumSort) -> &'static str {
    if sort == AlbumSort::Favorited {
        ""
    } else {
        EFFECTIVE_ALBUM_FAV_PRED
    }
}

fn seeded_walk_inner(sort: AlbumSort, shape: SmartAlbumShape, rule: ViewRule) -> String {
    let keys = album_keys(sort, shape.descending);
    let residual = residual_clause(shape.mode);
    format!(
        "SELECT {} {} WHERE {ALBUM_FILTER}{residual}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        seeded_from(sort),
        rule.on("a.id"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

fn catalog_walk_inner(sort: AlbumSort, shape: SmartAlbumShape, lead: ViewLead) -> String {
    let keys = album_keys(sort, shape.descending);
    let (from, view) = catalog_from(sort, lead);
    let fav = catalog_fav_pred(sort);
    let residual = residual_clause(shape.mode);
    // Keeps SQLite 3.54 on the title index for page 1 until a covering album title index lands.
    let title_range = if sort == AlbumSort::Name
        && !shape.after_cursor
        && matches!(lead, ViewLead::Walk | ViewLead::Rest)
    {
        " AND a.title_folded >= ''"
    } else {
        ""
    };
    format!(
        "SELECT {} {from} WHERE {ALBUM_FILTER}{fav}{residual}{view}{title_range}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// A walk from the top, for a key at a position or the letters.
fn top(mode: MatchMode, descending: bool) -> SmartAlbumShape {
    SmartAlbumShape {
        mode,
        descending,
        after_cursor: false,
    }
}

pub(crate) fn smart_album_seeded_page(
    sort: AlbumSort,
    shape: SmartAlbumShape,
    rule: ViewRule,
) -> String {
    format!("{ALBUM_SEED_WITH}{}", seeded_walk_inner(sort, shape, rule))
}

pub(crate) fn smart_album_seeded_key_at(
    mode: MatchMode,
    sort: AlbumSort,
    descending: bool,
    rule: ViewRule,
) -> String {
    format!(
        "{ALBUM_SEED_WITH}{}",
        key_at(seeded_walk_inner(sort, top(mode, descending), rule))
    )
}

pub(crate) fn smart_album_seeded_letters(
    mode: MatchMode,
    sort: AlbumSort,
    rule: ViewRule,
) -> String {
    let walk = seeded_walk_inner(sort, top(mode, false), rule);
    format!(
        "{ALBUM_SEED_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_album_seeded_count(mode: MatchMode, rule: ViewRule) -> String {
    let residual = residual_clause(mode);
    format!(
        "{ALBUM_SEED_WITH}SELECT COUNT(*) FROM seed CROSS JOIN local_albums a ON a.id = seed.album_id WHERE {ALBUM_FILTER}{residual}{}",
        rule.on("a.id")
    )
}

pub(crate) fn smart_album_catalog_page(
    sort: AlbumSort,
    shape: SmartAlbumShape,
    lead: ViewLead,
) -> String {
    format!(
        "{ALBUM_CATALOG_WITH}{}",
        catalog_walk_inner(sort, shape, lead)
    )
}

pub(crate) fn smart_album_catalog_key_at(
    mode: MatchMode,
    sort: AlbumSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    format!(
        "{ALBUM_CATALOG_WITH}{}",
        key_at(catalog_walk_inner(sort, top(mode, descending), lead))
    )
}

pub(crate) fn smart_album_catalog_letters(
    mode: MatchMode,
    sort: AlbumSort,
    lead: ViewLead,
) -> String {
    let walk = catalog_walk_inner(sort, top(mode, false), lead);
    format!(
        "{ALBUM_CATALOG_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_album_catalog_count(mode: MatchMode, lead: ViewLead) -> String {
    let residual = residual_clause(mode);
    let (from, view) = lead.albums();
    format!(
        "{ALBUM_CATALOG_WITH}SELECT COUNT(*) FROM {from} WHERE {ALBUM_FILTER}{EFFECTIVE_ALBUM_FAV_PRED}{residual}{view}"
    )
}
