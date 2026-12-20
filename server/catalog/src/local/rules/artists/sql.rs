//! Static `sql!` statements and families for smart artist filter rules.
//!
//! Split into `Seeded` (bounded via `LIMIT 5001` probes on favourite and rating
//! arms) and `Catalog` (driving off `library_artist_counts s`), materializing
//! `residual_rules` once per query. Uses uniform sort keys
//! (`favorite_artist_keys`) across `Seeded` and `Catalog` so cursor shapes stay
//! identical regardless of planner dispatch.
//!
//! The lists a person's view narrows run `Catalog` too, over an
//! [`ArtistTally`] in place of the kept counts: an artist's albums and
//! appearances are then the view's. `ByName` reads them in name order
//! instead, testing each artist, which a large library's first pages do
//! with far fewer rows.

#![allow(unused_parens)]

use super::super::sql::MatchMode;
use crate::local::sql::{
    ARTIST_TOTAL_COLUMNS, LETTER_BUCKET, after, artist_led_tracks_over, artist_min_appearances,
    artist_min_led_tracks, favorite_artist_keys, key_at, key_columns, order_by, rated_within,
};
use crate::local::stores::{ArtistScope, ArtistSort};
use crate::local::view::sql::{ArtistTally, ViewRule, ViewWalkRule};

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

    /// A view's artists in name order, each tested for an album of it.
    family SMART_ARTIST_BY_NAME_PAGE = smart_artist_by_name_page;
    family SMART_ARTIST_BY_NAME_KEY_AT = smart_artist_by_name_key_at;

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

fn min_tracks_pred(scope: WebArtistScope, rule: ViewRule) -> String {
    let led = || artist_min_led_tracks("s.local_artist_id", rule);
    let appearances = || artist_min_appearances("s.local_artist_id", rule);
    let reaches = match scope {
        WebArtistScope::AlbumArtists => led(),
        WebArtistScope::Contributors => appearances(),
        WebArtistScope::All => format!("{} OR {}", led(), appearances()),
    };
    format!(" AND (? IS NULL OR ({reaches}) = ?)")
}

fn tally_min_tracks_pred(scope: WebArtistScope, tally: ArtistTally) -> String {
    if tally.has_inline_tracks() {
        return match scope {
            WebArtistScope::AlbumArtists => " AND (? IS NULL OR (s.led_tracks > ?) = ?)".to_owned(),
            WebArtistScope::Contributors => {
                " AND (? IS NULL OR (s.appear_tracks > ?) = ?)".to_owned()
            }
            WebArtistScope::All => {
                " AND (? IS NULL OR (s.led_tracks > ? OR s.appear_tracks > ?) = ?)".to_owned()
            }
        };
    }
    min_tracks_pred(scope, tally.rule())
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

fn catalog_from(sort: ArtistSort, tally: ArtistTally) -> String {
    let counts = tally.table();
    let base = if sort == ArtistSort::Favorited {
        format!(
            "catalog_user_favorites fav \
         CROSS JOIN {counts} ON s.local_artist_id = fav.item_id \
         CROSS JOIN local_artists r ON r.id = s.local_artist_id"
        )
    } else {
        format!(
            "{counts} \
         CROSS JOIN local_artists r ON r.id = s.local_artist_id"
        )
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
    let mt = min_tracks_pred(scope, ViewRule::Everything);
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
    sort: ArtistSort,
    shape: SmartArtistShape,
    tally: ArtistTally,
) -> String {
    let keys = favorite_artist_keys(sort, shape.descending);
    let sf = scope_filter(scope);
    let mt = tally_min_tracks_pred(scope, tally);
    let fav_where = catalog_fav_where(sort);
    let fav_pred = catalog_fav_pred(sort);
    let residual = residual_clause(shape.mode);
    format!(
        "SELECT {} {} \
         WHERE {fav_where} AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{fav_pred}{residual}{} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        catalog_from(sort, tally),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// A walk from the top, for a key at a position or the letters.
fn top(mode: MatchMode, descending: bool) -> SmartArtistShape {
    SmartArtistShape {
        mode,
        descending,
        after_cursor: false,
    }
}

pub(crate) fn smart_artist_seeded_page(
    scope: WebArtistScope,
    sort: ArtistSort,
    shape: SmartArtistShape,
) -> String {
    let keys = favorite_artist_keys(sort, shape.descending);
    let sf = scope_filter(scope);
    let mt = min_tracks_pred(scope, ViewRule::Everything);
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
    let mt = min_tracks_pred(scope, ViewRule::Everything);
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
    tally: ArtistTally,
) -> String {
    format!(
        "{ARTIST_CATALOG_WITH}{}{}",
        tally.with(),
        catalog_walk_inner(scope, sort, shape, tally)
    )
}

pub(crate) fn smart_artist_catalog_key_at(
    scope: WebArtistScope,
    mode: MatchMode,
    sort: ArtistSort,
    descending: bool,
    tally: ArtistTally,
) -> String {
    format!(
        "{ARTIST_CATALOG_WITH}{}{}",
        tally.with(),
        key_at(catalog_walk_inner(
            scope,
            sort,
            top(mode, descending),
            tally
        ))
    )
}

pub(crate) fn smart_artist_catalog_letters(
    scope: WebArtistScope,
    mode: MatchMode,
    tally: ArtistTally,
) -> String {
    let walk = catalog_walk_inner(scope, ArtistSort::Name, top(mode, false), tally);
    format!(
        "{ARTIST_CATALOG_WITH}{}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter",
        tally.with()
    )
}

pub(crate) fn smart_artist_catalog_scope_count(
    scope: WebArtistScope,
    mode: MatchMode,
    tally: ArtistTally,
) -> String {
    let sf = scope_filter(scope);
    let mt = tally_min_tracks_pred(scope, tally);
    let residual = residual_clause(mode);
    format!(
        "{ARTIST_CATALOG_WITH}{}SELECT COUNT(*) FROM {} \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){sf}{mt}{ARTIST_RATED_PRED}{EFFECTIVE_ARTIST_FAV_PRED}{residual}",
        tally.with(),
        tally.table()
    )
}

pub(crate) fn smart_artist_catalog_totals(mode: MatchMode, tally: ArtistTally) -> String {
    let residual = residual_clause(mode);
    format!(
        "{ARTIST_CATALOG_WITH}{}{ARTIST_TOTAL_COLUMNS}FROM {} \
         WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){ARTIST_RATED_PRED}{EFFECTIVE_ARTIST_FAV_PRED}{residual}",
        tally.with(),
        tally.table()
    )
}

/// Whether an artist leads more than `?` indexed tracks in the albums the
/// mode-split `rule` keeps.
fn artist_min_led_tracks_walk(artist_id: &str, rule: ViewWalkRule, hidden: bool) -> String {
    if rule == ViewWalkRule::Everything {
        return artist_min_led_tracks(artist_id, ViewRule::Everything);
    }
    artist_led_tracks_over(
        artist_id,
        &rule.on_with_hidden("mla", "id", hidden),
        &rule.on_with_hidden("mlb", "id", hidden),
    )
}

/// Whether a contributor, over the artist id column `artist_id`, reaches a
/// number of appearances in the mode-split [`ViewWalkRule`] form.
fn artist_min_appearances_walk(artist_id: &str, rule: ViewWalkRule, hidden: bool) -> String {
    format!(
        "(SELECT COALESCE(SUM(map.indexed_tracks), 0) \
         FROM library_artist_album_credits map WHERE map.local_artist_id = {artist_id} \
         AND map.live = 1 AND map.appearance = 1{}) > ?",
        rule.on_with_hidden("map", "local_album_id", hidden),
    )
}

fn min_tracks_pred_walk(scope: WebArtistScope, rule: ViewWalkRule) -> String {
    let hidden = rule == ViewWalkRule::WalkWholeNotIn;
    let led = || {
        format!(
            "(s.album_count > 0 AND {})",
            artist_min_led_tracks_walk("s.local_artist_id", rule, hidden)
        )
    };
    let appearances = || {
        format!(
            "(s.appearance_count > 0 AND {})",
            artist_min_appearances_walk("s.local_artist_id", rule, hidden)
        )
    };
    let reaches = match scope {
        WebArtistScope::AlbumArtists => led(),
        WebArtistScope::Contributors => appearances(),
        WebArtistScope::All => format!("{} OR {}", led(), appearances()),
    };
    format!(" AND (? IS NULL OR ({reaches}) = ?)")
}

/// The name order with each artist tested for an album of the view in the
/// scope: led, appeared on, or either. Uses the mode-split [`ViewWalkRule`]
/// and guards led/appearance probes by `s.album_count > 0` /
/// `s.appearance_count > 0` so artists with zero server-wide credits skip them.
fn by_name_walk(scope: WebArtistScope, shape: SmartArtistShape, rule: ViewWalkRule) -> String {
    let keys = favorite_artist_keys(ArtistSort::Name, shape.descending);
    let mt = min_tracks_pred_walk(scope, rule);
    let residual = residual_clause(shape.mode);
    // Both the min-tracks test and the in-view test probe the rule, so every
    // scope materializes the hidden removed-album ids once.
    let hidden = rule == ViewWalkRule::WalkWholeNotIn;
    let led_view = || format!("(s.album_count > 0 AND {})", rule.leads_on("r.id", hidden));
    let app_view = || {
        format!(
            "(s.appearance_count > 0 AND {})",
            rule.appears_on("r.id", hidden)
        )
    };
    let in_view = match scope {
        WebArtistScope::AlbumArtists => led_view(),
        WebArtistScope::Contributors => app_view(),
        WebArtistScope::All => format!("({} OR {})", led_view(), app_view()),
    };
    format!(
        "SELECT {} FROM local_artists r INDEXED BY idx_local_artists_folded \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id \
         WHERE (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\'){mt}{ARTIST_RATED_PRED}{EFFECTIVE_ARTIST_FAV_PRED}{residual} \
         AND {in_view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// `ARTIST_CATALOG_WITH` plus the materialized `hidden` CTE when the walk
/// needs it.
fn by_name_with(rule: ViewWalkRule) -> String {
    match rule.hidden_cte() {
        Some(cte) => format!("{}, {cte} ", ARTIST_CATALOG_WITH.trim_end()),
        None => ARTIST_CATALOG_WITH.to_owned(),
    }
}

pub(crate) fn smart_artist_by_name_page(
    scope: WebArtistScope,
    shape: SmartArtistShape,
    rule: ViewWalkRule,
) -> String {
    format!("{}{}", by_name_with(rule), by_name_walk(scope, shape, rule))
}

pub(crate) fn smart_artist_by_name_key_at(
    scope: WebArtistScope,
    mode: MatchMode,
    descending: bool,
    rule: ViewWalkRule,
) -> String {
    format!(
        "{}{}",
        by_name_with(rule),
        key_at(by_name_walk(scope, top(mode, descending), rule))
    )
}
