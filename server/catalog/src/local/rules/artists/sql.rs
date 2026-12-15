//! Static `sql!` statements and families for smart artist filter rules.
//!
//! Split into `Seeded` (bounded via `LIMIT 5001` probes on favourite and rating
//! arms) and `Catalog` (driving off `library_artist_counts s`), materializing
//! `residual_rules` once per query. Uses uniform sort keys
//! (`favorite_artist_keys`) across `Seeded` and `Catalog` so cursor shapes stay
//! identical regardless of planner dispatch.

#![allow(unused_parens)]

use super::super::sql::MatchMode;
use crate::local::sql::{
    ARTIST_TOTAL_COLUMNS, LETTER_BUCKET, after, artist_min_appearances, artist_min_led_tracks,
    favorite_artist_keys, key_at, key_columns, order_by, rated_within,
};
use crate::local::stores::{ArtistScope, ArtistSort};

droppedneedle_kernel::sql_choice! {
    /// Artist scopes served on `/api/v3/library/artists`.
    pub(crate) enum WebArtistScope {
        All,
        AlbumArtists,
        Contributors,
    }
}

impl WebArtistScope {
    pub(crate) const fn from_scope(scope: ArtistScope) -> Self {
        match scope {
            ArtistScope::All | ArtistScope::WithMusic => Self::All,
            ArtistScope::AlbumArtists => Self::AlbumArtists,
            ArtistScope::Contributors => Self::Contributors,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Positive seed arm for capped artist-driver probing (`LIMIT 5001`).
    pub(crate) enum ArtistSeedProbe {
        Favorite,
        Rating,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Packs artist page dimensions to stay within `sql!`'s 4-parameter builder limit.
    pub(crate) struct SmartArtistShape {
        pub(crate) mode: MatchMode,
        pub(crate) descending: bool,
        pub(crate) after_cursor: bool,
    }
}

droppedneedle_kernel::sql! {
    /// Covering/indexed probes (`LIMIT 5001`) deciding whether a positive
    /// artist rule arm qualifies for `Seeded` (`<= 5,000`) or falls back to `Catalog`.
    family ARTIST_SEED_PROBE = artist_seed_probe;

    /// Seeded artist CTE (favourite and rating positive arms) plus materialized
    /// `residual_rules` parsed once per query.
    /// Binds: `s_fav` (0/1), `user_id`, `s_rating` JSON, `user_id`, `residual` JSON.
    pub(crate) fragment ARTIST_SEED_WITH = "WITH \
        seed(artist_id) AS MATERIALIZED ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE ? = 1 AND fav.user_id = ? AND fav.item_kind = 'artist' \
            UNION \
            SELECT ur.item_id \
            FROM json_each(?) rr \
            CROSS JOIN catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
                ON ur.user_id = ? AND ur.item_kind = 'artist' \
               AND ur.rating BETWEEN CAST(json_extract(rr.value, '$.n1') AS INTEGER) \
                                 AND CAST(json_extract(rr.value, '$.n2') AS INTEGER) \
        ), \
        residual_rules(k, op, n1, n2) AS MATERIALIZED ( \
            SELECT \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER) \
            FROM json_each(?) \
        ) ";

    /// Catalog artist CTE: materializes `residual_rules` once per query without
    /// a seed CTE. Binds: `residual` JSON.
    pub(crate) fragment ARTIST_CATALOG_WITH = "WITH \
        residual_rules(k, op, n1, n2) AS MATERIALIZED ( \
            SELECT \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER) \
            FROM json_each(?) \
        ) ";

    /// Residual single-rule predicate over `s.local_artist_id` (`library_artist_counts`)
    /// and `r` (`residual_rules`). Binds `user_id` three times (rating unrated,
    /// rating range, favorite).
    pub(crate) fragment ARTIST_RULE_PRED = "CASE r.k \
        WHEN 'rating' THEN CASE \
            WHEN r.op = 'is_unrated' THEN NOT EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'artist' AND ur.item_id = s.local_artist_id \
            ) \
            ELSE EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'artist' AND ur.item_id = s.local_artist_id \
                  AND ur.rating BETWEEN r.n1 AND r.n2 \
            ) \
        END \
        WHEN 'favorite' THEN (EXISTS ( \
            SELECT 1 FROM catalog_user_favorites fav_r \
            WHERE fav_r.user_id = ? AND fav_r.item_kind = 'artist' AND fav_r.item_id = s.local_artist_id \
        ) = r.n1) \
        ELSE 0 \
    END";

    /// Optional effective-favourites predicate for `Catalog` artist queries that
    /// do not already join `catalog_user_favorites fav`. Binds `user_id` twice or NULL twice.
    pub(crate) fragment EFFECTIVE_ARTIST_FAV_PRED = " AND (? IS NULL OR EXISTS ( \
        SELECT 1 FROM catalog_user_favorites ef \
        WHERE ef.user_id = ? AND ef.item_kind = 'artist' AND ef.item_id = s.local_artist_id \
    ))";

    /// Optional toolbar rating filter over `s.local_artist_id`.
    /// Binds `user_id` (or NULL), `user_id` (or NULL), `low`, `high`.
    pub(crate) fragment ARTIST_RATED_PRED = (concat!(
        " AND (? IS NULL OR ",
        rated_within!("artist", "s.local_artist_id"),
        ")"
    ));

    family SMART_ARTIST_SEEDED_PAGE = smart_artist_seeded_page;
    family SMART_ARTIST_SEEDED_KEY_AT = smart_artist_seeded_key_at;
    family SMART_ARTIST_SEEDED_LETTERS = smart_artist_seeded_letters;
    family SMART_ARTIST_SEEDED_SCOPE_COUNT = smart_artist_seeded_scope_count;
    family SMART_ARTIST_SEEDED_TOTALS = smart_artist_seeded_totals;

    family SMART_ARTIST_CATALOG_PAGE = smart_artist_catalog_page;
    family SMART_ARTIST_CATALOG_KEY_AT = smart_artist_catalog_key_at;
    family SMART_ARTIST_CATALOG_LETTERS = smart_artist_catalog_letters;
    family SMART_ARTIST_CATALOG_SCOPE_COUNT = smart_artist_catalog_scope_count;
    family SMART_ARTIST_CATALOG_TOTALS = smart_artist_catalog_totals;

    /// Letter counts returned by the smart artist letters families.
    pub(crate) row SmartArtistLetterCount for family [
        smart_artist_seeded_letters,
        smart_artist_catalog_letters,
    ] {
        letter: i64,
        counted: i64,
    }

    /// Combined `(total, led, contributors)` row when `min_tracks` is absent.
    pub(crate) row SmartArtistTotalsRow for family [
        smart_artist_seeded_totals,
        smart_artist_catalog_totals,
    ] {
        total: i64,
        led: i64,
        contributors: i64,
    }
}

/// Capped (`LIMIT 5001`) covering-index probe for one positive artist seed arm.
pub(crate) fn artist_seed_probe(probe: ArtistSeedProbe) -> String {
    match probe {
        ArtistSeedProbe::Favorite => "SELECT COUNT(*) FROM ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
            LIMIT 5001 \
        )"
        .to_owned(),
        ArtistSeedProbe::Rating => "SELECT COUNT(*) FROM ( \
            SELECT ur.item_id \
            FROM catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
            WHERE ur.user_id = ? AND ur.item_kind = 'artist' \
              AND ur.rating BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
    }
}

fn scope_filter(scope: WebArtistScope) -> &'static str {
    match scope {
        WebArtistScope::All => "",
        WebArtistScope::AlbumArtists => " AND s.album_count > 0",
        WebArtistScope::Contributors => " AND (s.album_count = 0 OR s.appearance_count > 0)",
    }
}

fn min_tracks_pred(scope: WebArtistScope) -> &'static str {
    match scope {
        WebArtistScope::AlbumArtists => concat!(
            " AND (? IS NULL OR (",
            artist_min_led_tracks!("s.local_artist_id"),
            ") = ?)"
        ),
        WebArtistScope::Contributors => concat!(
            " AND (? IS NULL OR (",
            artist_min_appearances!("s.local_artist_id"),
            ") = ?)"
        ),
        WebArtistScope::All => concat!(
            " AND (? IS NULL OR (",
            artist_min_led_tracks!("s.local_artist_id"),
            " OR ",
            artist_min_appearances!("s.local_artist_id"),
            ") = ?)"
        ),
    }
}

fn residual_clause(mode: MatchMode) -> String {
    match mode {
        MatchMode::All => format!(
            " AND NOT EXISTS (SELECT 1 FROM residual_rules r WHERE ({ARTIST_RULE_PRED}) IS NOT 1)"
        ),
        MatchMode::Any => format!(
            " AND (NOT EXISTS (SELECT 1 FROM residual_rules) \
             OR EXISTS (SELECT 1 FROM residual_rules r WHERE ({ARTIST_RULE_PRED}) = 1))"
        ),
    }
}

fn sort_extra_join(sort: ArtistSort) -> &'static str {
    match sort {
        ArtistSort::MyPlays => {
            " LEFT JOIN (SELECT local_artist_id, COUNT(*) AS total \
              FROM library_play_history WHERE user_id = ? AND local_artist_id IS NOT NULL \
              GROUP BY local_artist_id) plays ON plays.local_artist_id = r.id"
        }
        ArtistSort::ServerPlays => {
            " LEFT JOIN media_server_play_counts server_plays \
              ON server_plays.item_kind = 'artist' AND server_plays.item_id = r.id"
        }
        ArtistSort::Name
        | ArtistSort::AlbumCount
        | ArtistSort::AppearanceCount
        | ArtistSort::DateAdded
        | ArtistSort::Favorited => "",
    }
}

fn seeded_from(sort: ArtistSort) -> String {
    let fav = if sort == ArtistSort::Favorited {
        " CROSS JOIN catalog_user_favorites fav \
            ON fav.user_id = ? AND fav.item_kind = 'artist' AND fav.item_id = r.id"
    } else {
        ""
    };
    let extra = sort_extra_join(sort);
    format!(
        "FROM seed \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = seed.artist_id \
         CROSS JOIN local_artists r ON r.id = s.local_artist_id{fav}{extra}"
    )
}

fn catalog_from(sort: ArtistSort) -> String {
    let base = if sort == ArtistSort::Favorited {
        "catalog_user_favorites fav \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
         CROSS JOIN local_artists r ON r.id = s.local_artist_id"
    } else {
        "library_artist_counts s \
         CROSS JOIN local_artists r ON r.id = s.local_artist_id"
    };
    let extra = sort_extra_join(sort);
    format!("FROM {base}{extra}")
}

fn catalog_fav_where(sort: ArtistSort) -> &'static str {
    if sort == ArtistSort::Favorited {
        "fav.item_kind = 'artist' AND fav.user_id = ?"
    } else {
        "1=1"
    }
}

fn catalog_fav_pred(sort: ArtistSort) -> &'static str {
    if sort == ArtistSort::Favorited {
        ""
    } else {
        EFFECTIVE_ARTIST_FAV_PRED
    }
}

fn seeded_walk_inner(
    scope: WebArtistScope,
    mode: MatchMode,
    sort: ArtistSort,
    descending: bool,
) -> String {
    let keys = favorite_artist_keys(sort, descending);
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope);
    let residual = residual_clause(mode);
    format!(
        "SELECT {} {} \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{residual} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        seeded_from(sort),
        order_by(&keys),
    )
}

fn catalog_walk_inner(
    scope: WebArtistScope,
    mode: MatchMode,
    sort: ArtistSort,
    descending: bool,
) -> String {
    let keys = favorite_artist_keys(sort, descending);
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope);
    let fav_where = catalog_fav_where(sort);
    let fav_pred = catalog_fav_pred(sort);
    let residual = residual_clause(mode);
    format!(
        "SELECT {} {} \
         WHERE {fav_where} AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{fav_pred}{residual} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        catalog_from(sort),
        order_by(&keys),
    )
}

pub(crate) fn smart_artist_seeded_page(
    scope: WebArtistScope,
    sort: ArtistSort,
    shape: SmartArtistShape,
) -> String {
    let keys = favorite_artist_keys(sort, shape.descending);
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope);
    let residual = residual_clause(shape.mode);
    format!(
        "{ARTIST_SEED_WITH}SELECT {} {} \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{residual}{} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        seeded_from(sort),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

pub(crate) fn smart_artist_seeded_key_at(
    scope: WebArtistScope,
    mode: MatchMode,
    sort: ArtistSort,
    descending: bool,
) -> String {
    format!(
        "{ARTIST_SEED_WITH}{}",
        key_at(seeded_walk_inner(scope, mode, sort, descending))
    )
}

pub(crate) fn smart_artist_seeded_letters(scope: WebArtistScope, mode: MatchMode) -> String {
    let walk = seeded_walk_inner(scope, mode, ArtistSort::Name, false);
    format!(
        "{ARTIST_SEED_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_artist_seeded_scope_count(scope: WebArtistScope, mode: MatchMode) -> String {
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope);
    let residual = residual_clause(mode);
    format!(
        "{ARTIST_SEED_WITH}SELECT COUNT(*) FROM seed \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = seed.artist_id \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{residual}"
    )
}

pub(crate) fn smart_artist_seeded_totals(mode: MatchMode) -> String {
    let residual = residual_clause(mode);
    format!(
        "{ARTIST_SEED_WITH}{ARTIST_TOTAL_COLUMNS}FROM seed \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = seed.artist_id \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){ARTIST_RATED_PRED}{residual}"
    )
}

pub(crate) fn smart_artist_catalog_page(
    scope: WebArtistScope,
    sort: ArtistSort,
    shape: SmartArtistShape,
) -> String {
    let keys = favorite_artist_keys(sort, shape.descending);
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope);
    let fav_where = catalog_fav_where(sort);
    let fav_pred = catalog_fav_pred(sort);
    let residual = residual_clause(shape.mode);
    format!(
        "{ARTIST_CATALOG_WITH}SELECT {} {} \
         WHERE {fav_where} AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{fav_pred}{residual}{} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        catalog_from(sort),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

pub(crate) fn smart_artist_catalog_key_at(
    scope: WebArtistScope,
    mode: MatchMode,
    sort: ArtistSort,
    descending: bool,
) -> String {
    format!(
        "{ARTIST_CATALOG_WITH}{}",
        key_at(catalog_walk_inner(scope, mode, sort, descending))
    )
}

pub(crate) fn smart_artist_catalog_letters(scope: WebArtistScope, mode: MatchMode) -> String {
    let walk = catalog_walk_inner(scope, mode, ArtistSort::Name, false);
    format!(
        "{ARTIST_CATALOG_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_artist_catalog_scope_count(scope: WebArtistScope, mode: MatchMode) -> String {
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope);
    let residual = residual_clause(mode);
    format!(
        "{ARTIST_CATALOG_WITH}SELECT COUNT(*) FROM library_artist_counts s \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{EFFECTIVE_ARTIST_FAV_PRED}{residual}"
    )
}

pub(crate) fn smart_artist_catalog_totals(mode: MatchMode) -> String {
    let residual = residual_clause(mode);
    format!(
        "{ARTIST_CATALOG_WITH}{ARTIST_TOTAL_COLUMNS}FROM library_artist_counts s \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){ARTIST_RATED_PRED}{EFFECTIVE_ARTIST_FAV_PRED}{residual}"
    )
}
