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
use rusqlite::types::Value;

use crate::collections::sql::preferred_album_cover_expr;
use crate::local::sql::{
    FAVORITE_TRACKS, LETTER_BUCKET, LIVE_TRACK_WALK, OrderKey, SHUFFLE_SEED, TRACK_COLUMNS,
    TRACK_LIKE, TRACK_LOOKUPS, TRACK_SCOPE, TRACK_TEXT_LIKE, after, key_at, key_columns,
    live_track_words, order_by, track_codec, track_keys, track_play_sort_join, track_words,
};
use crate::local::stores::TrackSort;
use crate::local::view::sql::{MineRule, ViewLead, ViewRule, hydrate_track_page};

droppedneedle_kernel::sql_choice! {
    /// Whether residual rules require every rule to match or any rule to match.
    pub enum MatchMode {
        All,
        Any,
    }
}

droppedneedle_kernel::sql_choice! {
    /// How residual track rules combine: flat all/any, or all-of-any / any-of-all clauses.
    pub enum TrackMatch {
        All,
        Any,
        AllOfAny,
        AnyOfAll,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Positive seed arm for capped-driver probing (`LIMIT 5001`).
    pub enum TrackSeedProbe {
        Favorite,
        Rating,
        Artist,
        Genre,
        Year,
        Plays,
        Recent,
        Added,
        AlbumArtist,
        SoundTag,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album-cover order for saved playlist summaries: the four index orders.
    pub enum CoverSort {
        Title,
        DateAdded,
        Artist,
        Album,
    }
}

impl CoverSort {
    /// The cover order's equivalent summary order.
    pub const fn to_summary_sort(self) -> SummarySort {
        match self {
            Self::Title => SummarySort::Title,
            Self::DateAdded => SummarySort::DateAdded,
            Self::Artist => SummarySort::Artist,
            Self::Album => SummarySort::Album,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Orders a saved smart playlist summary can take: the four cover orders
    /// plus a limited playlist's personal order.
    pub enum SummarySort {
        Title,
        DateAdded,
        Artist,
        Album,
        Plays,
        Rating,
        LastPlayed,
    }
}

impl SummarySort {
    pub const fn smart(self) -> SmartSort {
        match self {
            Self::Title => SmartSort::Title,
            Self::DateAdded => SmartSort::DateAdded,
            Self::Artist => SmartSort::Artist,
            Self::Album => SmartSort::Album,
            Self::Plays => SmartSort::Plays,
            Self::Rating => SmartSort::Rating,
            Self::LastPlayed => SmartSort::LastPlayed,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Orders a rule-filtered track page takes: every library track order plus
    /// the caller's own plays, stars and last play.
    pub enum SmartSort {
        ServerPlays,
        Title,
        DateAdded,
        Artist,
        Album,
        Random,
        Favorited,
        Plays,
        Rating,
        LastPlayed,
    }
}

impl SmartSort {
    /// The base library order, or `None` for a personal order.
    pub const fn base(self) -> Option<TrackSort> {
        match self {
            Self::ServerPlays => Some(TrackSort::ServerPlays),
            Self::Title => Some(TrackSort::Title),
            Self::DateAdded => Some(TrackSort::DateAdded),
            Self::Artist => Some(TrackSort::Artist),
            Self::Album => Some(TrackSort::Album),
            Self::Random => Some(TrackSort::Random),
            Self::Favorited => Some(TrackSort::Favorited),
            Self::Plays | Self::Rating | Self::LastPlayed => None,
        }
    }
}

impl From<TrackSort> for SmartSort {
    fn from(sort: TrackSort) -> Self {
        match sort {
            TrackSort::ServerPlays => Self::ServerPlays,
            TrackSort::Title => Self::Title,
            TrackSort::DateAdded => Self::DateAdded,
            TrackSort::Artist => Self::Artist,
            TrackSort::Album => Self::Album,
            TrackSort::Random => Self::Random,
            TrackSort::Favorited => Self::Favorited,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Packs track page dimensions to stay within `sql!`'s 4-parameter builder limit.
    pub struct SmartTrackShape {
        pub mode: TrackMatch,
        pub descending: bool,
        pub after_cursor: bool,
    }
}

droppedneedle_kernel::sql! {
    /// Resolve referenced artist identifiers through live rows, merged aliases,
    /// and direct `retired_into_artist_id` pointers in one batched read.
    /// Binds one JSON array of artist identifiers.
    pub CURRENT_ARTISTS = "WITH resolved(asked_id, live_id) AS ( \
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
    pub row ResolvedArtist for [CURRENT_ARTISTS] {
        asked_id: String,
        live_id: Option<String>,
        display_name: Option<String>,
    }

    /// Covering-index probes (`LIMIT 5001`) deciding whether a positive rule
    /// arm qualifies for `Seeded` (`<= 5,000`) or falls back to `Catalog`.
    family TRACK_SEED_PROBE = track_seed_probe;

    /// Seeded track CTE (positive arms for favourite, rating, artist, genre,
    /// year, play count, recent play, added, and album artist) plus
    /// materialized `residual_rules` parsed once per query.
    /// Binds: `s_fav` (0/1), `user_id`, `s_rating` JSON, `user_id`,
    /// `s_artist` JSON, `s_genre` JSON, `s_year` JSON, `s_plays` JSON,
    /// `user_id`, `s_plays` JSON, `s_recent` JSON, `user_id`, `s_added` JSON,
    /// `s_album_artist` JSON, `s_album_artist` JSON, `residual` JSON.
    pub fragment TRACK_SEED_WITH = "WITH \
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
            UNION \
            SELECT tn.id \
            FROM json_each(?) dn \
            CROSS JOIN local_tracks tn INDEXED BY idx_local_tracks_recent \
                ON tn.availability = 'indexed' AND tn.imported_at >= CAST(dn.value AS INTEGER) \
            UNION \
            SELECT tb.id \
            FROM json_each(?) ab \
            CROSS JOIN local_albums la2 INDEXED BY idx_local_albums_artist_id \
                ON la2.album_artist_id = ab.value \
            CROSS JOIN local_tracks tb INDEXED BY idx_local_tracks_album_order \
                ON tb.local_album_id = la2.id \
            UNION \
            SELECT tc.id \
            FROM json_each(?) ab2 \
            CROSS JOIN local_album_artists lb2 INDEXED BY idx_local_album_artists_reverse \
                ON lb2.local_artist_id = ab2.value \
            CROSS JOIN local_tracks tc INDEXED BY idx_local_tracks_album_order \
                ON tc.local_album_id = lb2.local_album_id \
            UNION \
            SELECT st.local_track_id \
            FROM json_each(?) stg \
            CROSS JOIN library_track_sound_tags st INDEXED BY idx_library_track_sound_tags_lookup \
                ON st.analysis_version = CAST(json_extract(stg.value, '$.n1') AS INTEGER) \
               AND st.tag_slug = json_extract(stg.value, '$.s') \
            CROSS JOIN local_tracks st_t \
                ON st_t.id = st.local_track_id \
               AND st_t.stat_revision = st.stat_revision \
        ), \
        residual_rules(g, k, op, n1, n2, s) AS MATERIALIZED ( \
            SELECT \
                CAST(json_extract(value, '$.g') AS INTEGER), \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER), \
                json_extract(value, '$.s') \
            FROM json_each(?) \
        ), \
        residual_clauses(g) AS MATERIALIZED (SELECT DISTINCT g FROM residual_rules) ";

    /// Catalog CTE: materializes `residual_rules` once per query without a
    /// seed CTE. Binds: `residual` JSON.
    pub fragment TRACK_CATALOG_WITH = "WITH \
        residual_rules(g, k, op, n1, n2, s) AS MATERIALIZED ( \
            SELECT \
                CAST(json_extract(value, '$.g') AS INTEGER), \
                json_extract(value, '$.k'), \
                json_extract(value, '$.op'), \
                CAST(json_extract(value, '$.n1') AS INTEGER), \
                CAST(json_extract(value, '$.n2') AS INTEGER), \
                json_extract(value, '$.s') \
            FROM json_each(?) \
        ), \
        residual_clauses(g) AS MATERIALIZED (SELECT DISTINCT g FROM residual_rules) ";

    /// Optional effective-favourites predicate for `Catalog` queries that do
    /// not already join `FAVORITE_TRACKS`. Binds `user_id` twice or NULL twice.
    pub fragment EFFECTIVE_FAV_PRED = " AND (? IS NULL OR EXISTS ( \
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
    family SMART_TRACK_SOUND_TAG_COUNT = smart_track_sound_tag_count;

    /// Seeded live-track count used by the single-rule complement fast-path
    /// for saved smart playlist summaries.
    pub SMART_PLAYLIST_SEEDED_COUNT = TRACK_SEED_WITH
        + "SELECT COUNT(*) \
        FROM seed \
        CROSS JOIN local_tracks t ON t.id = seed.track_id AND +t.availability = 'indexed' \
        CROSS JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL";

    /// Single-pass count + top-8 distinct album covers for a seeded (`<= 5,000`)
    /// saved smart playlist.
    family SMART_PLAYLIST_SUMMARY_SEEDED = smart_playlist_summary_seeded;

    /// Row returned by [`SMART_PLAYLIST_SUMMARY_SEEDED`].
    pub row SmartPlaylistSummaryRow for family [smart_playlist_summary_seeded] {
        row_kind: i64,
        track_count: i64,
        cover_url: Option<String>,
        album_id: Option<String>,
        release_group_mbid: Option<String>,
        first_pos: i64,
        seconds: i64,
    }

    /// Streaming track count and duration for a `Catalog` saved smart playlist.
    family SMART_PLAYLIST_CATALOG_COUNT = smart_playlist_catalog_count;

    /// Row returned by [`SMART_PLAYLIST_CATALOG_COUNT`].
    pub row SmartPlaylistCount for family [smart_playlist_catalog_count] {
        track_count: i64,
        seconds: i64,
    }

    /// Sort-index cover walk for a `Catalog` saved smart playlist (stopped in
    /// Rust once 8 distinct album cover candidates or `item_limit` tracks are
    /// seen).
    family SMART_PLAYLIST_CATALOG_COVERS = smart_playlist_catalog_covers;

    /// Row returned by [`SMART_PLAYLIST_CATALOG_COVERS`].
    pub row SmartPlaylistCoverRow for family [smart_playlist_catalog_covers] {
        cover_url: Option<String>,
        album_id: String,
        release_group_mbid: Option<String>,
    }

    /// Letter counts returned by the smart track letters families.
    pub row SmartLetterCount for family [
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
pub fn track_seed_probe(probe: TrackSeedProbe) -> String {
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
        TrackSeedProbe::Added => "SELECT COUNT(*) FROM ( \
            SELECT tn.id \
            FROM local_tracks tn INDEXED BY idx_local_tracks_recent \
            WHERE tn.availability = 'indexed' AND tn.imported_at >= ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::AlbumArtist => "SELECT COUNT(*) FROM ( \
            SELECT tb.id \
            FROM local_albums la2 INDEXED BY idx_local_albums_artist_id \
            CROSS JOIN local_tracks tb INDEXED BY idx_local_tracks_album_order \
                ON tb.local_album_id = la2.id \
            WHERE la2.album_artist_id = ? \
            UNION \
            SELECT tc.id \
            FROM local_album_artists lb2 INDEXED BY idx_local_album_artists_reverse \
            CROSS JOIN local_tracks tc INDEXED BY idx_local_tracks_album_order \
                ON tc.local_album_id = lb2.local_album_id \
            WHERE lb2.local_artist_id = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::SoundTag => "SELECT COUNT(*) FROM ( \
            SELECT st.local_track_id \
            FROM library_track_sound_tags st INDEXED BY idx_library_track_sound_tags_lookup \
            WHERE st.analysis_version = ? AND st.tag_slug = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
    }
}

/// Residual single-rule predicate over `t` (`local_tracks`) and `r`
/// (`residual_rules`). Binds `user_id` eight times (rating unrated, rating
/// range, favorite, play_count zero, play_count range, last_played never,
/// last_played in_last, last_played not_in_last).
fn track_rule_pred() -> &'static str {
    concat!(
        "CASE r.k \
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
        WHEN 'album_artist' THEN ((EXISTS ( \
            SELECT 1 FROM local_albums aa_r \
            WHERE aa_r.id = t.local_album_id AND aa_r.album_artist_id = r.s \
        ) OR EXISTS ( \
            SELECT 1 FROM local_album_artists laa_r \
            WHERE laa_r.local_album_id = t.local_album_id AND laa_r.local_artist_id = r.s \
        )) = r.n1) \
        WHEN 'genre' THEN (EXISTS ( \
            SELECT 1 FROM local_track_genres g_r \
            WHERE g_r.local_track_id = t.id AND g_r.folded_name = r.s \
        ) = r.n1) \
        WHEN 'year' THEN (t.year IS NOT NULL AND t.year BETWEEN r.n1 AND r.n2) \
        WHEN 'duration' THEN (t.duration_seconds IS NOT NULL \
            AND t.duration_seconds BETWEEN r.n1 AND r.n2) \
        WHEN 'date_added' THEN CASE \
            WHEN r.op = 'in_last' THEN t.imported_at >= r.n1 \
            ELSE t.imported_at < r.n1 \
        END \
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
        WHEN 'lossless' THEN ((instr(r.s, ',' || LOWER(",
        track_codec!("t"),
        ") || ',') > 0) = r.n1) \
        WHEN 'sound_tag' THEN (r.n2 > 0 AND (EXISTS ( \
            SELECT 1 FROM library_track_sound_tags st_r \
            WHERE st_r.local_track_id = t.id \
              AND st_r.analysis_version = r.n2 \
              AND st_r.tag_slug = r.s \
              AND st_r.stat_revision = t.stat_revision \
        ) = r.n1)) \
        ELSE 0 \
    END"
    )
}

fn residual_clause(mode: TrackMatch) -> String {
    let pred = track_rule_pred();
    match mode {
        TrackMatch::All => {
            format!(" AND NOT EXISTS (SELECT 1 FROM residual_rules r WHERE ({pred}) IS NOT 1)")
        }
        TrackMatch::Any => format!(
            " AND (NOT EXISTS (SELECT 1 FROM residual_rules) \
             OR EXISTS (SELECT 1 FROM residual_rules r WHERE ({pred}) = 1))"
        ),
        TrackMatch::AllOfAny => format!(
            " AND NOT EXISTS (SELECT 1 FROM residual_clauses c WHERE NOT EXISTS ( \
             SELECT 1 FROM residual_rules r \
             WHERE r.g = c.g AND ({pred}) = 1))"
        ),
        TrackMatch::AnyOfAll => format!(
            " AND EXISTS (SELECT 1 FROM residual_clauses c WHERE NOT EXISTS ( \
             SELECT 1 FROM residual_rules r \
             WHERE r.g = c.g AND ({pred}) IS NOT 1))"
        ),
    }
}

fn plays_sort_join(seeded: bool) -> &'static str {
    if seeded {
        " LEFT JOIN ( \
            SELECT sp.track_id AS tid, \
                (SELECT COUNT(*) FROM library_play_history h INDEXED BY idx_play_history_user_track \
                 WHERE h.user_id = ? AND h.local_track_id = sp.track_id AND h.played_at <= ?) AS plays, \
                (SELECT MAX(h.played_at) FROM library_play_history h INDEXED BY idx_play_history_user_track \
                 WHERE h.user_id = ? AND h.local_track_id = sp.track_id AND h.played_at <= ?) AS last_at \
            FROM seed sp) up ON up.tid = t.id"
    } else {
        " LEFT JOIN ( \
            SELECT h.local_track_id AS tid, COUNT(*) AS plays, MAX(h.played_at) AS last_at \
            FROM library_play_history h INDEXED BY idx_play_history_user_track \
            WHERE h.user_id = ? AND h.local_track_id >= '' AND h.played_at <= ? \
            GROUP BY h.local_track_id) up ON up.tid = t.id"
    }
}

fn rating_sort_join() -> &'static str {
    " LEFT JOIN catalog_user_ratings ur_s \
        ON ur_s.user_id = ? AND ur_s.item_kind = 'track' AND ur_s.item_id = t.id"
}

/// The join a personal or base track order needs, in the slot after the seed row.
pub fn smart_sort_join(sort: SmartSort, seeded: bool) -> &'static str {
    match sort {
        SmartSort::Plays | SmartSort::LastPlayed => plays_sort_join(seeded),
        SmartSort::Rating => rating_sort_join(),
        _ => sort.base().map(track_play_sort_join).unwrap_or_default(),
    }
}

/// The keys of one smart order. Personal orders break ties by title then id.
pub fn smart_sort_keys(sort: SmartSort, descending: bool) -> Vec<OrderKey> {
    match sort {
        SmartSort::Plays => vec![
            ("COALESCE(up.plays, 0)", descending),
            ("t.title_folded", false),
            ("t.id", false),
        ],
        SmartSort::LastPlayed => vec![
            ("COALESCE(up.last_at, 0)", descending),
            ("t.title_folded", false),
            ("t.id", false),
        ],
        SmartSort::Rating => vec![
            ("COALESCE(ur_s.rating, 0)", descending),
            ("t.title_folded", false),
            ("t.id", false),
        ],
        _ => sort
            .base()
            .map(|base| track_keys(base, descending))
            .unwrap_or_default(),
    }
}

/// The binds a personal sort join consumes: the user, and the snapshot clock
/// for play-history orders (twice per seeded track for the count and last
/// played subqueries).
pub fn smart_sort_binds(sort: SmartSort, user_id: &str, at_ms: i64, seeded: bool) -> Vec<Value> {
    match sort {
        SmartSort::Plays | SmartSort::LastPlayed => {
            let pair = || [Value::Text(user_id.to_owned()), Value::Integer(at_ms)];
            if seeded {
                let mut values = Vec::from(pair());
                values.extend(pair());
                values
            } else {
                Vec::from(pair())
            }
        }
        SmartSort::Rating => vec![Value::Text(user_id.to_owned())],
        _ => Vec::new(),
    }
}

fn seeded_fav_join(sort: SmartSort) -> &'static str {
    if sort == SmartSort::Favorited {
        " CROSS JOIN catalog_user_favorites fav \
            ON fav.user_id = ? AND fav.item_kind = 'track' AND fav.item_id = t.id"
    } else {
        ""
    }
}

fn seeded_from(sort: SmartSort, with_lookups: bool) -> String {
    let fav = seeded_fav_join(sort);
    let lookups = if with_lookups { TRACK_LOOKUPS } else { "" };
    let seed = if sort == SmartSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = smart_sort_join(sort, true);
    if lookups.is_empty() {
        format!("FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id{fav}{seed}{plays}")
    } else {
        format!(
            "FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id{fav} {lookups}{seed}{plays}"
        )
    }
}

/// What a catalog statement reads, and the view's part of its `WHERE`.
fn catalog_from(sort: SmartSort, with_lookups: bool, lead: ViewLead) -> (String, String) {
    let (base, view) = if sort == SmartSort::Favorited {
        (FAVORITE_TRACKS, lead.rule().on("t.local_album_id"))
    } else {
        lead.tracks()
    };
    let lookups = if with_lookups { TRACK_LOOKUPS } else { "" };
    let seed = if sort == SmartSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = smart_sort_join(sort, false);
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

fn catalog_fav_pred(sort: SmartSort) -> &'static str {
    if sort == SmartSort::Favorited {
        ""
    } else {
        EFFECTIVE_FAV_PRED
    }
}

fn seeded_page(sort: SmartSort, shape: SmartTrackShape, rule: ViewRule, text: &str) -> String {
    let keys = smart_sort_keys(sort, shape.descending);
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

fn catalog_page(sort: SmartSort, shape: SmartTrackShape, lead: ViewLead, text: &str) -> String {
    let keys = smart_sort_keys(sort, shape.descending);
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
    mode: TrackMatch,
    sort: SmartSort,
    descending: bool,
    rule: ViewRule,
    text: &str,
) -> String {
    let keys = smart_sort_keys(sort, descending);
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
    sort: SmartSort,
    lead: ViewLead,
    text: &str,
) -> String {
    let keys = smart_sort_keys(sort, shape.descending);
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
    mode: TrackMatch,
    sort: SmartSort,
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

pub fn smart_track_seeded_page_like(
    sort: SmartSort,
    shape: SmartTrackShape,
    rule: ViewRule,
) -> String {
    seeded_page(sort, shape, rule, TRACK_LIKE)
}

pub fn smart_track_seeded_page_words(
    short: ListLen,
    sort: TrackSort,
    shape: SmartTrackShape,
    rule: ViewRule,
) -> String {
    seeded_page(sort.into(), shape, rule, &track_words(short))
}

pub fn smart_track_seeded_key_at_like(
    mode: TrackMatch,
    sort: SmartSort,
    descending: bool,
    rule: ViewRule,
) -> String {
    format!(
        "{TRACK_SEED_WITH}{}",
        key_at(seeded_walk_inner(mode, sort, descending, rule, TRACK_LIKE))
    )
}

pub fn smart_track_seeded_key_at_words(
    short: ListLen,
    mode: TrackMatch,
    sort: SmartSort,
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

pub fn smart_track_seeded_letters_like(
    mode: TrackMatch,
    sort: TrackSort,
    rule: ViewRule,
) -> String {
    let walk = seeded_walk_inner(mode, sort.into(), false, rule, TRACK_LIKE);
    format!(
        "{TRACK_SEED_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub fn smart_track_seeded_letters_words(
    short: ListLen,
    mode: TrackMatch,
    sort: TrackSort,
    rule: ViewRule,
) -> String {
    let walk = seeded_walk_inner(mode, sort.into(), false, rule, &track_words(short));
    format!(
        "{TRACK_SEED_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub fn smart_track_seeded_count_like(mode: TrackMatch, rule: ViewRule) -> String {
    let residual = residual_clause(mode);
    format!(
        "{TRACK_SEED_WITH}SELECT COUNT(*) FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id WHERE {TRACK_LIKE}{TRACK_SCOPE}{residual}{}",
        rule.on("t.local_album_id")
    )
}

pub fn smart_track_seeded_count_words(short: ListLen, mode: TrackMatch, rule: ViewRule) -> String {
    let residual = residual_clause(mode);
    format!(
        "{TRACK_SEED_WITH}SELECT COUNT(*) FROM seed CROSS JOIN local_tracks t ON t.id = seed.track_id WHERE {}{TRACK_SCOPE}{residual}{}",
        track_words(short),
        rule.on("t.local_album_id")
    )
}

pub fn smart_track_catalog_page_like(
    sort: SmartSort,
    shape: SmartTrackShape,
    lead: ViewLead,
) -> String {
    let text = catalog_like(lead);
    catalog_page(sort, shape, lead, &text)
}

pub fn smart_track_catalog_page_words(
    short: ListLen,
    sort: TrackSort,
    shape: SmartTrackShape,
    lead: ViewLead,
) -> String {
    let text = match lead {
        ViewLead::Everything => track_words(short),
        _ => live_track_words(LIVE_TRACK_WALK, short),
    };
    catalog_page(sort.into(), shape, lead, &text)
}

pub fn smart_track_catalog_key_at_like(
    mode: TrackMatch,
    sort: SmartSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    let text = format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}");
    format!(
        "{TRACK_CATALOG_WITH}{}",
        key_at(catalog_top(mode, sort, descending, lead, &text))
    )
}

pub fn smart_track_catalog_key_at_words(
    short: ListLen,
    mode: TrackMatch,
    sort: SmartSort,
    descending: bool,
    lead: ViewLead,
) -> String {
    let text = live_track_words(LIVE_TRACK_WALK, short);
    format!(
        "{TRACK_CATALOG_WITH}{}",
        key_at(catalog_top(mode, sort, descending, lead, &text))
    )
}

pub fn smart_track_catalog_letters_like(
    mode: TrackMatch,
    sort: TrackSort,
    lead: ViewLead,
) -> String {
    let text = format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}");
    let walk = catalog_top(mode, sort.into(), false, lead, &text);
    format!(
        "{TRACK_CATALOG_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub fn smart_track_catalog_letters_words(
    short: ListLen,
    mode: TrackMatch,
    sort: TrackSort,
    lead: ViewLead,
) -> String {
    let text = live_track_words(LIVE_TRACK_WALK, short);
    let walk = catalog_top(mode, sort.into(), false, lead, &text);
    format!(
        "{TRACK_CATALOG_WITH}SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter"
    )
}

pub fn smart_track_catalog_count_like(mode: TrackMatch, lead: ViewLead) -> String {
    let residual = residual_clause(mode);
    let (from, view) = lead.tracks();
    format!(
        "{TRACK_CATALOG_WITH}SELECT COUNT(*) FROM {from} WHERE {}{TRACK_SCOPE}{EFFECTIVE_FAV_PRED}{residual}{view}",
        catalog_like(lead)
    )
}

pub fn smart_track_catalog_count_words(short: ListLen, mode: TrackMatch, lead: ViewLead) -> String {
    let residual = residual_clause(mode);
    let (from, view) = lead.tracks();
    format!(
        "{TRACK_CATALOG_WITH}SELECT COUNT(*) FROM {from} WHERE {}{TRACK_SCOPE}{EFFECTIVE_FAV_PRED}{residual}{view}",
        track_words(short)
    )
}

/// Direct covering-index count for a single `sound_tag` rule when
/// `SmartPlan::Catalog` avoids scanning `local_tracks` with residual CTEs.
/// Uses the same O(1) retired-album short-circuit guard as `LIVE_TRACK_WALK`.
/// Binds: `analysis_version`, `tag_slug`.
pub fn smart_track_sound_tag_count(rule: ViewRule) -> String {
    format!(
        "SELECT COUNT(*) \
         FROM library_track_sound_tags st INDEXED BY idx_library_track_sound_tags_lookup \
         CROSS JOIN local_tracks t ON t.id = st.local_track_id \
           AND t.stat_revision = st.stat_revision \
           AND +t.availability = 'indexed' \
         WHERE st.analysis_version = ? AND st.tag_slug = ? \
           AND (NOT EXISTS (SELECT 1 FROM local_albums ra \
                CROSS JOIN local_tracks rt ON rt.local_album_id = ra.id \
                AND rt.availability = 'indexed' WHERE ra.retired_into_album_id >= '') \
             OR NOT EXISTS (SELECT 1 FROM local_albums ra \
                WHERE ra.id = t.local_album_id AND +ra.retired_into_album_id IS NOT NULL)){}",
        rule.on("t.local_album_id")
    )
}

pub fn smart_playlist_summary_seeded(
    mode: TrackMatch,
    sort: SummarySort,
    descending: bool,
    has_limit: bool,
    rule: MineRule,
) -> String {
    let keys = smart_sort_keys(sort.smart(), descending);
    let order = order_by(&keys);
    let sort_join = smart_sort_join(sort.smart(), true);
    let residual = residual_clause(mode);
    let cover_expr = preferred_album_cover_expr!("a", "w", "ae");
    let kept = rule.on("t", "local_album_id");
    let limit_clause = if has_limit { " LIMIT ?" } else { "" };
    format!(
        "{TRACK_SEED_WITH}, \
        matched AS MATERIALIZED ( \
            SELECT \
                {cover_expr} AS cover_url, \
                a.id AS album_id, \
                CASE \
                    WHEN w.local_album_id IS NULL AND trim(COALESCE(ae.release_group_mbid, '')) != '' \
                        THEN lower(trim(ae.release_group_mbid)) \
                    ELSE NULL \
                END AS release_group_mbid, \
                CAST(ROUND(t.duration_seconds) AS INTEGER) AS seconds, \
                ROW_NUMBER() OVER (ORDER BY {order}) AS pos \
            FROM seed \
            CROSS JOIN local_tracks t ON t.id = seed.track_id AND +t.availability = 'indexed' \
            CROSS JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL \
            {sort_join} \
            LEFT JOIN local_album_artwork w \
                ON w.local_album_id = a.id AND w.source IN ('folder', 'embedded', 'manual') \
            LEFT JOIN local_album_external_identities ae \
                ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
            WHERE 1=1{residual}{kept} \
            ORDER BY {order}{limit_clause} \
        ), \
        distinct_covers AS ( \
            SELECT cover_url, release_group_mbid, MIN(album_id) AS album_id, MIN(pos) AS first_pos \
            FROM matched \
            WHERE cover_url IS NOT NULL \
            GROUP BY cover_url, release_group_mbid \
        ), \
        top_covers AS ( \
            SELECT cover_url, release_group_mbid, album_id, first_pos \
            FROM distinct_covers \
            ORDER BY first_pos ASC, cover_url ASC \
            LIMIT 8 \
        ) \
        SELECT 0 AS row_kind, COUNT(*) AS track_count, NULL AS cover_url, NULL AS album_id, \
            NULL AS release_group_mbid, 0 AS first_pos, COALESCE(SUM(seconds), 0) AS seconds \
            FROM matched \
        UNION ALL \
        SELECT 1 AS row_kind, 0 AS track_count, cover_url, album_id, release_group_mbid, \
            first_pos, 0 AS seconds \
            FROM top_covers \
        ORDER BY row_kind ASC, first_pos ASC, cover_url ASC"
    )
}

pub fn smart_playlist_catalog_count(mode: TrackMatch, rule: MineRule) -> String {
    let residual = residual_clause(mode);
    let kept = rule.on("t", "local_album_id");
    format!(
        "{TRACK_CATALOG_WITH}SELECT COUNT(*) AS track_count, \
            COALESCE(SUM(CAST(ROUND(t.duration_seconds) AS INTEGER)), 0) AS seconds \
         FROM local_tracks t WHERE {LIVE_TRACK_WALK}{residual}{kept}"
    )
}

pub fn smart_playlist_catalog_covers(
    mode: TrackMatch,
    sort: SummarySort,
    descending: bool,
    rule: MineRule,
) -> String {
    let keys = smart_sort_keys(sort.smart(), descending);
    let order = order_by(&keys);
    let sort_join = smart_sort_join(sort.smart(), false);
    let residual = residual_clause(mode);
    let cover_expr = preferred_album_cover_expr!("a", "w", "ae");
    format!(
        "{TRACK_CATALOG_WITH}SELECT \
            {cover_expr} AS cover_url, \
            a.id AS album_id, \
            CASE \
                WHEN w.local_album_id IS NULL AND trim(COALESCE(ae.release_group_mbid, '')) != '' \
                    THEN lower(trim(ae.release_group_mbid)) \
                ELSE NULL \
            END AS release_group_mbid \
        FROM local_tracks t \
        CROSS JOIN local_albums a ON a.id = t.local_album_id AND +a.retired_into_album_id IS NULL \
        {sort_join} \
        LEFT JOIN local_album_artwork w \
            ON w.local_album_id = a.id AND w.source IN ('folder', 'embedded', 'manual') \
        LEFT JOIN local_album_external_identities ae \
            ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
        WHERE t.availability = 'indexed'{residual}{kept} \
        ORDER BY {order}",
        kept = rule.on("t", "local_album_id")
    )
}
