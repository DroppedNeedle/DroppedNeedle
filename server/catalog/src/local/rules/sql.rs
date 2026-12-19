//! Static `sql!` statements and families for smart library filters.
//!
//! Split cleanly into `Seeded` (bounded via `LIMIT 5001` probes and joining
//! `FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id` so SQLite
//! never flips join order on an empty database) and `Catalog` (sort-index
//! walks used when no positive seed exists or every positive seed exceeds
//! `SEED_CAP`). `SMART_TRACK_SEEDED_*`, `TRACK_SEED_PROBE`, and
//! `CURRENT_ARTISTS` stay out of `TRACK_WALKS` in `persist_schema.rs`.
//!
//! They also serve the lists a person's view narrows, with no rules when
//! the request has none: `Catalog` takes a [`ViewLead`], which says where
//! the walk starts, and `Seeded` a [`ViewRule`] on the seeds. A narrowed
//! `Catalog` page answers its keys alone, since most leads sort every row
//! they read; the caller reads the page's tracks by id.

use droppedneedle_kernel::db::statement::ListLen;

use super::SmartPlaylistSort;
use crate::collections::sql::preferred_album_cover_expr;
use crate::local::sql::{
    FAVORITE_TRACKS, LETTER_BUCKET, LIVE_TRACK_WALK, SHUFFLE_SEED, TRACK_COLUMNS, TRACK_LIKE,
    TRACK_LOOKUPS, TRACK_SCOPE, TRACK_TEXT_LIKE, after, key_at, key_columns, live_track_words,
    order_by, track_keys, track_play_sort_join, track_words,
};
use crate::local::stores::TrackSort;
use crate::local::view::sql::{MineRule, ViewLead, ViewRule, hydrate_track_page};

droppedneedle_kernel::sql_choice! {
    /// Whether residual rules require every rule to match or any rule to match.
    pub(crate) enum MatchMode {
        All,
        Any,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Positive seed arm for capped-driver probing (`LIMIT 5001`).
    pub(crate) enum TrackSeedProbe {
        Favorite,
        Rating,
        Artist,
        Genre,
        Year,
        Plays,
        Recent,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Packs track page dimensions to stay within `sql!`'s 4-parameter builder limit.
    pub(crate) struct SmartTrackShape {
        pub(crate) mode: MatchMode,
        pub(crate) descending: bool,
        pub(crate) after_cursor: bool,
    }
}

droppedneedle_kernel::sql! {
    /// Resolve referenced artist identifiers through live rows, merged aliases,
    /// and direct `retired_into_artist_id` pointers in one batched read.
    /// Binds one JSON array of artist identifiers.
    pub(crate) CURRENT_ARTISTS = "WITH resolved(asked_id, live_id) AS ( \
        SELECT q.value, COALESCE( \
            (SELECT a.id FROM local_artists a \
             WHERE a.id = q.value AND a.retired_into_artist_id IS NULL), \
            (SELECT r.id FROM local_artist_aliases x \
             JOIN local_artists r ON r.id = x.local_artist_id \
             WHERE x.alias = lower(q.value) AND r.retired_into_artist_id IS NULL LIMIT 1), \
            (SELECT r.id FROM local_artists a \
             JOIN local_artists r ON r.id = a.retired_into_artist_id \
             WHERE a.id = q.value AND r.retired_into_artist_id IS NULL LIMIT 1) \
        ) FROM json_each(?) q \
    ) \
    SELECT r.asked_id AS asked_id, r.live_id AS live_id, a.display_name AS display_name \
    FROM resolved r \
    LEFT JOIN local_artists a ON a.id = r.live_id";

    /// Resolved artist row returned by [`CURRENT_ARTISTS`].
    pub(crate) row ResolvedArtist for [CURRENT_ARTISTS] {
        asked_id: String,
        live_id: Option<String>,
        display_name: Option<String>,
    }

    /// Covering-index probes (`LIMIT 5001`) deciding whether a positive rule
    /// arm qualifies for `Seeded` (`<= 5,000`) or falls back to `Catalog`.
    family TRACK_SEED_PROBE = track_seed_probe;

    /// Seeded track CTE (positive arms for favourite, rating, artist, genre,
    /// year, play count, and recent play) plus materialized `residual_rules`
    /// parsed once per query.
    /// Binds: `s_fav` (0/1), `user_id`, `s_rating` JSON, `user_id`,
    /// `s_artist` JSON, `s_genre` JSON, `s_year` JSON, `s_plays` JSON,
    /// `user_id`, `s_plays` JSON, `s_recent` JSON, `user_id`, `residual` JSON.
    pub(crate) fragment TRACK_SEED_WITH = "WITH \
        seed(track_id) AS MATERIALIZED ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE ? = 1 AND fav.user_id = ? AND fav.item_kind = 'track' \
            UNION \
            SELECT ur.item_id \
            FROM json_each(?) rr \
            CROSS JOIN catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
                ON ur.user_id = ? AND ur.item_kind = 'track' \
               AND ur.rating BETWEEN CAST(json_extract(rr.value, '$.n1') AS INTEGER) \
                                 AND CAST(json_extract(rr.value, '$.n2') AS INTEGER) \
            UNION \
            SELECT ta.local_track_id \
            FROM json_each(?) ar \
            CROSS JOIN local_track_artists ta INDEXED BY idx_local_track_artists_reverse \
                ON ta.local_artist_id = ar.value \
            UNION \
            SELECT g.local_track_id \
            FROM json_each(?) gn \
            CROSS JOIN local_track_genres g INDEXED BY idx_local_track_genres_folded \
                ON g.folded_name = gn.value \
            UNION \
            SELECT ty.id \
            FROM json_each(?) yr \
            CROSS JOIN local_tracks ty INDEXED BY idx_local_tracks_year_id \
                ON ty.year BETWEEN CAST(json_extract(yr.value, '$.n1') AS INTEGER) \
                               AND CAST(json_extract(yr.value, '$.n2') AS INTEGER) \
            UNION \
            SELECT pc.local_track_id \
            FROM ( \
                SELECT h.local_track_id, COUNT(*) AS cnt \
                FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE EXISTS (SELECT 1 FROM json_each(?)) \
                  AND h.user_id = ? \
                  AND h.local_track_id >= '' \
                GROUP BY h.local_track_id \
            ) pc \
            WHERE EXISTS ( \
                SELECT 1 FROM json_each(?) pr \
                WHERE pc.cnt BETWEEN CAST(json_extract(pr.value, '$.n1') AS INTEGER) \
                                 AND CAST(json_extract(pr.value, '$.n2') AS INTEGER) \
            ) \
            UNION \
            SELECT h.local_track_id \
            FROM json_each(?) rc \
            CROSS JOIN library_play_history h INDEXED BY idx_play_history_user_played_track \
                ON h.user_id = ? AND h.played_at >= CAST(rc.value AS INTEGER) \
               AND h.local_track_id IS NOT NULL \
        ), \
        residual_rules(k, op, n1, n2, s) AS MATERIALIZED ( \
            SELECT \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER), \
                json_extract(value, '$.s') \
            FROM json_each(?) \
        ) ";

    /// Catalog CTE: materializes `residual_rules` once per query without a
    /// seed CTE. Binds: `residual` JSON.
    pub(crate) fragment TRACK_CATALOG_WITH = "WITH \
        residual_rules(k, op, n1, n2, s) AS MATERIALIZED ( \
            SELECT \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER), \
                json_extract(value, '$.s') \
            FROM json_each(?) \
        ) ";

    /// Residual single-rule predicate over `t` (`local_tracks`) and `r`
    /// (`residual_rules`). Binds `user_id` eight times (rating unrated,
    /// rating range, favorite, play_count zero, play_count range, last_played
    /// never, last_played in_last, last_played not_in_last).
    pub(crate) fragment TRACK_RULE_PRED = "CASE r.k \
        WHEN 'rating' THEN CASE \
            WHEN r.op = 'is_unrated' THEN NOT EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'track' AND ur.item_id = t.id \
            ) \
            ELSE EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'track' AND ur.item_id = t.id \
                  AND ur.rating BETWEEN r.n1 AND r.n2 \
            ) \
        END \
        WHEN 'favorite' THEN (EXISTS ( \
            SELECT 1 FROM catalog_user_favorites fav_r \
            WHERE fav_r.user_id = ? AND fav_r.item_kind = 'track' AND fav_r.item_id = t.id \
        ) = r.n1) \
        WHEN 'artist' THEN (EXISTS ( \
            SELECT 1 FROM local_track_artists ta_r \
            WHERE ta_r.local_track_id = t.id AND ta_r.local_artist_id = r.s \
        ) = r.n1) \
        WHEN 'genre' THEN (EXISTS ( \
            SELECT 1 FROM local_track_genres g_r \
            WHERE g_r.local_track_id = t.id AND g_r.folded_name = r.s \
        ) = r.n1) \
        WHEN 'year' THEN (t.year IS NOT NULL AND t.year BETWEEN r.n1 AND r.n2) \
        WHEN 'play_count' THEN CASE \
            WHEN r.n1 = 0 AND r.n2 = 0 THEN NOT EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id \
            ) \
            ELSE (( \
                SELECT COUNT(*) FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id \
            ) BETWEEN r.n1 AND r.n2) \
        END \
        WHEN 'last_played' THEN CASE \
            WHEN r.op = 'never' THEN NOT EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id \
            ) \
            WHEN r.op = 'in_last' THEN EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id AND h.played_at >= r.n1 \
            ) \
            WHEN r.op = 'not_in_last' THEN NOT EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id AND h.played_at >= r.n1 \
            ) \
            ELSE 0 \
        END \
        ELSE 0 \
    END";

    /// Optional effective-favourites predicate for `Catalog` queries that do
    /// not already join `FAVORITE_TRACKS`. Binds `user_id` twice or NULL twice.
    pub(crate) fragment EFFECTIVE_FAV_PRED = " AND (? IS NULL OR EXISTS ( \
        SELECT 1 FROM catalog_user_favorites ef \
        WHERE ef.user_id = ? AND ef.item_kind = 'track' AND ef.item_id = t.id \
    ))";

    family SMART_TRACK_SEEDED_PAGE_LIKE = smart_track_seeded_page_like;
    family SMART_TRACK_SEEDED_PAGE_WORDS = smart_track_seeded_page_words;
    family SMART_TRACK_SEEDED_KEY_AT_LIKE = smart_track_seeded_key_at_like;
    family SMART_TRACK_SEEDED_KEY_AT_WORDS = smart_track_seeded_key_at_words;
    family SMART_TRACK_SEEDED_LETTERS_LIKE = smart_track_seeded_letters_like;
    family SMART_TRACK_SEEDED_LETTERS_WORDS = smart_track_seeded_letters_words;
    family SMART_TRACK_SEEDED_COUNT_LIKE = smart_track_seeded_count_like;
    family SMART_TRACK_SEEDED_COUNT_WORDS = smart_track_seeded_count_words;

    family SMART_TRACK_CATALOG_PAGE_LIKE = smart_track_catalog_page_like;
    family SMART_TRACK_CATALOG_PAGE_WORDS = smart_track_catalog_page_words;
    family SMART_TRACK_CATALOG_KEY_AT_LIKE = smart_track_catalog_key_at_like;
    family SMART_TRACK_CATALOG_KEY_AT_WORDS = smart_track_catalog_key_at_words;
    family SMART_TRACK_CATALOG_LETTERS_LIKE = smart_track_catalog_letters_like;
    family SMART_TRACK_CATALOG_LETTERS_WORDS = smart_track_catalog_letters_words;
    family SMART_TRACK_CATALOG_COUNT_LIKE = smart_track_catalog_count_like;
    family SMART_TRACK_CATALOG_COUNT_WORDS = smart_track_catalog_count_words;

    /// Seeded live-track count used by the single-rule complement fast-path
    /// for saved smart playlist summaries.
    pub(crate) SMART_PLAYLIST_SEEDED_COUNT = TRACK_SEED_WITH
        + "SELECT COUNT(*) \
        FROM seed \
        CROSS JOIN local_tracks t ON t.id = seed.track_id AND +t.availability = 'indexed' \
        CROSS JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL";

    /// Single-pass count + top-8 distinct album covers for a seeded (`<= 5,000`)
    /// saved smart playlist.
    family SMART_PLAYLIST_SUMMARY_SEEDED = smart_playlist_summary_seeded;

    /// Row returned by [`SMART_PLAYLIST_SUMMARY_SEEDED`].
    pub(crate) row SmartPlaylistSummaryRow for family [smart_playlist_summary_seeded] {
        row_kind: i64,
        track_count: i64,
        cover_url: Option<String>,
        release_group_mbid: Option<String>,
        first_pos: i64,
    }

    /// Streaming track count for a `Catalog` saved smart playlist.
    family SMART_PLAYLIST_CATALOG_COUNT = smart_playlist_catalog_count;

    /// Sort-index cover walk for a `Catalog` saved smart playlist (stopped in
    /// Rust once 8 distinct album cover candidates or `item_limit` tracks are
    /// seen).
    family SMART_PLAYLIST_CATALOG_COVERS = smart_playlist_catalog_covers;

    /// Row returned by [`SMART_PLAYLIST_CATALOG_COVERS`].
    pub(crate) row SmartPlaylistCoverRow for family [smart_playlist_catalog_covers] {
        cover_url: Option<String>,
        release_group_mbid: Option<String>,
    }

    /// Letter counts returned by the smart track letters families.
    pub(crate) row SmartLetterCount for family [
        smart_track_seeded_letters_like,
        smart_track_seeded_letters_words,
        smart_track_catalog_letters_like,
        smart_track_catalog_letters_words,
    ] {
        letter: i64,
        counted: i64,
    }
}

/// Capped (`LIMIT 5001`) covering-index probe for one positive track seed arm.
pub(crate) fn track_seed_probe(probe: TrackSeedProbe) -> String {
    match probe {
        TrackSeedProbe::Favorite => "SELECT COUNT(*) FROM ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE fav.user_id = ? AND fav.item_kind = 'track' \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Rating => "SELECT COUNT(*) FROM ( \
            SELECT ur.item_id \
            FROM catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
            WHERE ur.user_id = ? AND ur.item_kind = 'track' \
              AND ur.rating BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Artist => "SELECT COUNT(*) FROM ( \
            SELECT ta.local_track_id \
            FROM local_track_artists ta INDEXED BY idx_local_track_artists_reverse \
            WHERE ta.local_artist_id = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Genre => "SELECT COUNT(*) FROM ( \
            SELECT g.local_track_id \
            FROM local_track_genres g INDEXED BY idx_local_track_genres_folded \
            WHERE g.folded_name = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Year => "SELECT COUNT(*) FROM ( \
            SELECT ty.id \
            FROM local_tracks ty INDEXED BY idx_local_tracks_year_id \
            WHERE ty.availability = 'indexed' \
              AND ty.year BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Plays => "SELECT COUNT(*) FROM ( \
            SELECT h.local_track_id \
            FROM library_play_history h INDEXED BY idx_play_history_user_track \
            WHERE h.user_id = ? AND h.local_track_id >= '' \
            GROUP BY h.local_track_id \
            HAVING COUNT(*) BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Recent => "SELECT COUNT(*) FROM ( \
            SELECT DISTINCT h.local_track_id \
            FROM library_play_history h INDEXED BY idx_play_history_user_played_track \
            WHERE h.user_id = ? AND h.played_at >= ? AND h.local_track_id IS NOT NULL \
            LIMIT 5001 \
        )"
        .to_owned(),
    }
}

fn residual_clause(mode: MatchMode) -> String {
    match mode {
        MatchMode::All => format!(
            " AND NOT EXISTS (SELECT 1 FROM residual_rules r WHERE ({TRACK_RULE_PRED}) IS NOT 1)"
        ),
        MatchMode::Any => format!(
            " AND (NOT EXISTS (SELECT 1 FROM residual_rules) \
             OR EXISTS (SELECT 1 FROM residual_rules r WHERE ({TRACK_RULE_PRED}) = 1))"
        ),
    }
}

fn seeded_fav_join(sort: TrackSort) -> &'static str {
    if sort == TrackSort::Favorited {
        " CROSS JOIN catalog_user_favorites fav \
            ON fav.user_id = ? AND fav.item_kind = 'track' AND fav.item_id = t.id"
    } else {
        ""
    }
}

fn seeded_from(sort: TrackSort, with_lookups: bool) -> String {
    let fav = seeded_fav_join(sort);
    let lookups = if with_lookups { TRACK_LOOKUPS } else { "" };
    let seed = if sort == TrackSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = track_play_sort_join(sort);
    if lookups.is_empty() {
        format!("FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id{fav}{seed}{plays}")
    } else {
        format!(
            "FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id{fav} {lookups}{seed}{plays}"
        )
    }
}

/// What a catalog statement reads, and the view's part of its `WHERE`.
fn catalog_from(sort: TrackSort, with_lookups: bool, lead: ViewLead) -> (String, String) {
    let (base, view) = if sort == TrackSort::Favorited {
        (FAVORITE_TRACKS, lead.rule().on("t.local_album_id"))
    } else {
        lead.tracks()
    };
    let lookups = if with_lookups { TRACK_LOOKUPS } else { "" };
    let seed = if sort == TrackSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = track_play_sort_join(sort);
    let from = if lookups.is_empty() {
        format!("FROM {base}{seed}{plays}")
    } else {
        format!("FROM {base} {lookups}{seed}{plays}")
    };
    (from, view)
}

/// The live test and substring match of a catalog total: a narrowed one
/// reads many tracks' keys, as a walk does.
fn catalog_like(lead: ViewLead) -> String {
    match lead {
        ViewLead::Everything => TRACK_LIKE.to_owned(),
        _ => format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}"),
    }
}

fn catalog_fav_pred(sort: TrackSort) -> &'static str {
    if sort == TrackSort::Favorited {
        ""
    } else {
        EFFECTIVE_FAV_PRED
    }
}

fn seeded_page(sort: TrackSort, shape: SmartTrackShape, rule: ViewRule, text: &str) -> String {
    let keys = track_keys(sort, shape.descending);
    let residual = residual_clause(shape.mode);
    if rule != ViewRule::Everything {
        let inner = format!(
            "SELECT {} {} WHERE {text}{TRACK_SCOPE}{residual}{}{} ORDER BY {} LIMIT ?",
            key_columns(&keys),
            seeded_from(sort, false),
            rule.on("t.local_album_id"),
            after(&keys, shape.after_cursor),
            order_by(&keys),
        );
        return format!("{TRACK_SEED_WITH}{}", hydrate_track_page(&keys, &inner));
    }
    format!(
        "{TRACK_SEED_WITH}SELECT {TRACK_COLUMNS}, {} {} WHERE {text}{TRACK_SCOPE}{residual}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        seeded_from(sort, true),
        rule.on("t.local_album_id"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

fn catalog_page(sort: TrackSort, shape: SmartTrackShape, lead: ViewLead, text: &str) -> String {
    let keys = track_keys(sort, shape.descending);
    if lead != ViewLead::Everything {
        let inner = catalog_walk_inner(shape, sort, lead, text);
        return format!("{TRACK_CATALOG_WITH}{}", hydrate_track_page(&keys, &inner));
    }
    let (from, _) = catalog_from(sort, true, lead);
    let fav = catalog_fav_pred(sort);
    let residual = residual_clause(shape.mode);
    format!(
        "{TRACK_CATALOG_WITH}SELECT {TRACK_COLUMNS}, {} {from} WHERE {text}{TRACK_SCOPE}{fav}{residual}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

fn seeded_walk_inner(
    mode: MatchMode,
    sort: TrackSort,
    descending: bool,
    rule: ViewRule,
    text: &str,
) -> String {
    let keys = track_keys(sort, descending);
    let residual = residual_clause(mode);
    format!(
        "SELECT {} {} WHERE {text}{TRACK_SCOPE}{residual}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        seeded_from(sort, false),
        rule.on("t.local_album_id"),
        order_by(&keys),
    )
}

fn catalog_walk_inner(
    shape: SmartTrackShape,
    sort: TrackSort,
    lead: ViewLead,
    text: &str,
) -> String {
    let keys = track_keys(sort, shape.descending);
    let (from, view) = catalog_from(sort, false, lead);
    let fav = catalog_fav_pred(sort);
    let residual = residual_clause(shape.mode);
    format!(
        "SELECT {} {from} WHERE {text}{TRACK_SCOPE}{fav}{residual}{view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// A catalog walk from the top, for a key at a position or the letters.
fn catalog_top(
    mode: MatchMode,
    sort: TrackSort,
    descending: bool,
    lead: ViewLead,
    text: &str,
) -> String {
    let shape = SmartTrackShape {
        mode,
        descending,
        after_cursor: false,
    };
    catalog_walk_inner(shape, sort, lead, text)
}

pub(crate) fn smart_track_seeded_page_like(
    sort: TrackSort,
    shape: SmartTrackShape,
    rule: ViewRule,
) -> String {
    seeded_page(sort, shape, rule, TRACK_LIKE)
}

pub(crate) fn smart_track_seeded_page_words(
    short: ListLen,
    sort: TrackSort,
    shape: SmartTrackShape,
    rule: ViewRule,
) -> String {
    seeded_page(sort, shape, rule, &track_words(short))
}

pub(crate) fn smart_track_seeded_key_at_like(
    mode: MatchMode,
    sort: TrackSort,
    descending: bool,
    rule: ViewRule,
) -> String {
    format!(
        "{TRACK_SEED_WITH}{}",
        key_at(seeded_walk_inner(mode, sort, descending, rule, TRACK_LIKE))
    )
}

pub(crate) fn smart_track_seeded_key_at_words(
    short: ListLen,
    mode: MatchMode,
    sort: TrackSort,
    descending: bool,
    rule: ViewRule,
) -> String {
    format!(
        "{TRACK_SEED_WITH}{}",
        key_at(seeded_walk_inner(
            mode,
            sort,
            descending,
            rule,
            &track_words(short)
        ))
    )
}

pub(crate) fn smart_track_seeded_letters_like(
    mode: MatchMode,
    sort: TrackSort,
    rule: ViewRule,
) -> String {
    let walk = seeded_walk_inner(mode, sort, false, rule, TRACK_LIKE);
    format!(
        "{TRACK_SEED_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_track_seeded_letters_words(
    short: ListLen,
    mode: MatchMode,
    sort: TrackSort,
    rule: ViewRule,
) -> String {
    let walk = seeded_walk_inner(mode, sort, false, rule, &track_words(short));
    format!(
        "{TRACK_SEED_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_track_seeded_count_like(mode: MatchMode, rule: ViewRule) -> String {
    let residual = residual_clause(mode);
    format!(
        "{TRACK_SEED_WITH}SELECT COUNT(*) FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id WHERE {TRACK_LIKE}{TRACK_SCOPE}{residual}{}",
        rule.on("t.local_album_id")
    )
}

pub(crate) fn smart_track_seeded_count_words(
    short: ListLen,
    mode: MatchMode,
    rule: ViewRule,
) -> String {
    let residual = residual_clause(mode);
    format!(
        "{TRACK_SEED_WITH}SELECT COUNT(*) FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id WHERE {}{TRACK_SCOPE}{residual}{}",
        track_words(short),
        rule.on("t.local_album_id")
    )
}

pub(crate) fn smart_track_catalog_page_like(
    sort: TrackSort,
    shape: SmartTrackShape,
    lead: ViewLead,
) -> String {
    let text = catalog_like(lead);
    catalog_page(sort, shape, lead, &text)
}

pub(crate) fn smart_track_catalog_page_words(
    short: ListLen,
    sort: TrackSort,
    shape: SmartTrackShape,
    lead: ViewLead,
) -> String {
    let text = match lead {
        ViewLead::Everything => track_words(short),
        _ => live_track_words(LIVE_TRACK_WALK, short),
    };
    catalog_page(sort, shape, lead, &text)
}

pub(crate) fn smart_track_catalog_key_at_like(
    mode: MatchMode,
    sort: TrackSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    let text = format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}");
    format!(
        "{TRACK_CATALOG_WITH}{}",
        key_at(catalog_top(mode, sort, descending, lead, &text))
    )
}

pub(crate) fn smart_track_catalog_key_at_words(
    short: ListLen,
    mode: MatchMode,
    sort: TrackSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    let text = live_track_words(LIVE_TRACK_WALK, short);
    format!(
        "{TRACK_CATALOG_WITH}{}",
        key_at(catalog_top(mode, sort, descending, lead, &text))
    )
}

pub(crate) fn smart_track_catalog_letters_like(
    mode: MatchMode,
    sort: TrackSort,
    lead: ViewLead,
) -> String {
    let text = format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}");
    let walk = catalog_top(mode, sort, false, lead, &text);
    format!(
        "{TRACK_CATALOG_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_track_catalog_letters_words(
    short: ListLen,
    mode: MatchMode,
    sort: TrackSort,
    lead: ViewLead,
) -> String {
    let text = live_track_words(LIVE_TRACK_WALK, short);
    let walk = catalog_top(mode, sort, false, lead, &text);
    format!(
        "{TRACK_CATALOG_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub(crate) fn smart_track_catalog_count_like(mode: MatchMode, lead: ViewLead) -> String {
    let residual = residual_clause(mode);
    let (from, view) = lead.tracks();
    format!(
        "{TRACK_CATALOG_WITH}SELECT COUNT(*) FROM {from} WHERE {}{TRACK_SCOPE}{EFFECTIVE_FAV_PRED}{residual}{view}",
        catalog_like(lead)
    )
}

pub(crate) fn smart_track_catalog_count_words(
    short: ListLen,
    mode: MatchMode,
    lead: ViewLead,
) -> String {
    let residual = residual_clause(mode);
    let (from, view) = lead.tracks();
    format!(
        "{TRACK_CATALOG_WITH}SELECT COUNT(*) FROM {from} WHERE {}{TRACK_SCOPE}{EFFECTIVE_FAV_PRED}{residual}{view}",
        track_words(short)
    )
}

pub(crate) fn smart_playlist_summary_seeded(
    mode: MatchMode,
    sort: SmartPlaylistSort,
    descending: bool,
    has_limit: bool,
    rule: MineRule,
) -> String {
    let keys = track_keys(sort.to_track_sort(), descending);
    let order = order_by(&keys);
    let residual = residual_clause(mode);
    let cover_expr = preferred_album_cover_expr!("a", "w", "ae");
    let kept = rule.on("t", "local_album_id");
    let limit_clause = if has_limit { " LIMIT ?" } else { "" };
    format!(
        "{TRACK_SEED_WITH}, \
        matched AS MATERIALIZED ( \
            SELECT \
                {cover_expr} AS cover_url, \
                CASE \
                    WHEN w.local_album_id IS NULL AND trim(COALESCE(ae.release_group_mbid, '')) != '' \
                        THEN lower(trim(ae.release_group_mbid)) \
                    ELSE NULL \
                END AS release_group_mbid, \
                ROW_NUMBER() OVER (ORDER BY {order}) AS pos \
            FROM seed \
            CROSS JOIN local_tracks t ON t.id = seed.track_id AND +t.availability = 'indexed' \
            CROSS JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL \
            LEFT JOIN local_album_artwork w \
                ON w.local_album_id = a.id AND w.source IN ('folder', 'embedded') \
            LEFT JOIN local_album_external_identities ae \
                ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
            WHERE 1=1{residual}{kept} \
            ORDER BY {order}{limit_clause} \
        ), \
        distinct_covers AS ( \
            SELECT cover_url, release_group_mbid, MIN(pos) AS first_pos \
            FROM matched \
            WHERE cover_url IS NOT NULL \
            GROUP BY cover_url, release_group_mbid \
        ), \
        top_covers AS ( \
            SELECT cover_url, release_group_mbid, first_pos \
            FROM distinct_covers \
            ORDER BY first_pos ASC, cover_url ASC \
            LIMIT 8 \
        ) \
        SELECT 0 AS row_kind, COUNT(*) AS track_count, NULL AS cover_url, NULL AS release_group_mbid, 0 AS first_pos \
            FROM matched \
        UNION ALL \
        SELECT 1 AS row_kind, 0 AS track_count, cover_url, release_group_mbid, first_pos \
            FROM top_covers \
        ORDER BY row_kind ASC, first_pos ASC, cover_url ASC"
    )
}

pub(crate) fn smart_playlist_catalog_count(mode: MatchMode, rule: MineRule) -> String {
    let residual = residual_clause(mode);
    let kept = rule.on("t", "local_album_id");
    format!(
        "{TRACK_CATALOG_WITH}SELECT COUNT(*) FROM local_tracks t WHERE {LIVE_TRACK_WALK}{residual}{kept}"
    )
}

pub(crate) fn smart_playlist_catalog_covers(
    mode: MatchMode,
    sort: SmartPlaylistSort,
    descending: bool,
    rule: MineRule,
) -> String {
    let keys = track_keys(sort.to_track_sort(), descending);
    let order = order_by(&keys);
    let residual = residual_clause(mode);
    let cover_expr = preferred_album_cover_expr!("a", "w", "ae");
    format!(
        "{TRACK_CATALOG_WITH}SELECT \
            {cover_expr} AS cover_url, \
            CASE \
                WHEN w.local_album_id IS NULL AND trim(COALESCE(ae.release_group_mbid, '')) != '' \
                    THEN lower(trim(ae.release_group_mbid)) \
                ELSE NULL \
            END AS release_group_mbid \
        FROM local_tracks t \
        CROSS JOIN local_albums a ON a.id = t.local_album_id AND +a.retired_into_album_id IS NULL \
        LEFT JOIN local_album_artwork w \
            ON w.local_album_id = a.id AND w.source IN ('folder', 'embedded') \
        LEFT JOIN local_album_external_identities ae \
            ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
        WHERE t.availability = 'indexed'{residual}{kept} \
        ORDER BY {order}",
        kept = rule.on("t", "local_album_id")
    )
}
