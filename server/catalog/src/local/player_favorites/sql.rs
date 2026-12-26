//! Indexed SQL statements for Jellyfin favorite track, album, and artist
//! browsing. Every statement drives from `catalog_user_favorites fav` (primary
//! key `(user_id, item_kind, item_id)`) via `CROSS JOIN` and guards secondary
//! status columns with unary `+` so SQLite never flips to a table or status
//! index scan even under skewed `sqlite_stat1` distributions.
//!
//! `fav.user_id = ?` is always bind index 0 (`nth == 0`), including shuffled
//! pages where `SHUFFLE_SEED` follows `FAVORITE_*`.

use droppedneedle_library::holdings::sql::Keep;

use crate::local::player::PlayedFilter;
use crate::local::sql::{
    FAVORITE_ALBUMS, FAVORITE_ARTISTS, FAVORITE_TRACKS, SHUFFLE_SEED, owned_album,
};
use crate::local::stores::ArtistScope;
use crate::local::view::artists::sql::artist_kept_scope;
use crate::local::view::sql::{MineRule, kept_on};

droppedneedle_kernel::sql! {
    /// Optional track filters after `fav.user_id`:
    /// 1-2: album_id (x2)
    /// 3-5: album_artist_ids JSON (x3)
    /// 6-7: artist_ids JSON (x2)
    /// 8-9: search_words JSON of LIKE patterns (x2)
    fragment FAV_TRACK_FILTERS = " AND (? IS NULL OR t.local_album_id = ?) \
        AND (? IS NULL OR a.album_artist_id IN (SELECT value FROM json_each(?)) \
             OR EXISTS (SELECT 1 FROM local_album_artists laa \
                        WHERE laa.local_album_id = a.id \
                        AND laa.local_artist_id IN (SELECT value FROM json_each(?)))) \
        AND (? IS NULL OR EXISTS (SELECT 1 FROM local_track_artists x \
                                  WHERE x.local_track_id = t.id \
                                  AND x.local_artist_id IN (SELECT value FROM json_each(?)))) \
        AND (? IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(?) w \
             WHERE (t.title_folded LIKE w.value ESCAPE '\\' \
                 OR t.artist_name_folded LIKE w.value ESCAPE '\\' \
                 OR t.album_title_folded LIKE w.value ESCAPE '\\') IS NOT 1))";
    /// Correlated play count for favorite track `t` joined with `catalog_user_play_marks m`.
    fragment TRACK_COUNTED_PLAYS = "(SELECT COUNT(*) FROM library_play_history ph \
        INDEXED BY idx_play_history_user_track \
        WHERE ph.user_id = fav.user_id AND ph.local_track_id = t.id \
        AND (m.marked_unplayed_at IS NULL OR ph.played_at / 1000 > m.marked_unplayed_at / 1000))";
    /// Correlated last-played timestamp for favorite track `t` joined with `catalog_user_play_marks m`.
    fragment TRACK_LAST_PLAYED = "COALESCE((SELECT MAX(ph.played_at) FROM library_play_history ph \
        INDEXED BY idx_play_history_user_track \
        WHERE ph.user_id = fav.user_id AND ph.local_track_id = t.id \
        AND (m.marked_unplayed_at IS NULL OR ph.played_at / 1000 > m.marked_unplayed_at / 1000)), \
        m.marked_played_at)";
    /// Optional album filters after `fav.user_id`:
    /// 1-3: album_artist_ids JSON (x3)
    /// 4-7: appears_on JSON (x4)
    /// 8-9: search_words JSON of LIKE patterns (x2)
    fragment FAV_ALBUM_FILTERS = " AND (? IS NULL OR a.album_artist_id IN (SELECT value FROM json_each(?)) \
             OR EXISTS (SELECT 1 FROM local_album_artists laa \
                        WHERE laa.local_album_id = a.id \
                        AND laa.local_artist_id IN (SELECT value FROM json_each(?)))) \
        AND (? IS NULL OR (a.album_artist_id NOT IN (SELECT value FROM json_each(?)) \
             AND NOT EXISTS (SELECT 1 FROM local_album_artists laa \
                             WHERE laa.local_album_id = a.id \
                             AND laa.local_artist_id IN (SELECT value FROM json_each(?))) \
             AND EXISTS (SELECT 1 FROM local_tracks atx \
                         INDEXED BY idx_local_tracks_album_availability \
                         JOIN local_track_artists ax ON ax.local_track_id = atx.id \
                         WHERE atx.local_album_id = a.id AND atx.availability = 'indexed' \
                         AND ax.local_artist_id IN (SELECT value FROM json_each(?))))) \
        AND (? IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(?) w \
             WHERE (a.title_folded LIKE w.value ESCAPE '\\' \
                 OR a.album_artist_name_folded LIKE w.value ESCAPE '\\') IS NOT 1))";
    /// Optional artist search filter after `fav.user_id`:
    /// 1-2: search_words JSON of LIKE patterns (x2)
    fragment FAV_ARTIST_FILTERS = " AND (? IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(?) w \
        WHERE (r.folded_name LIKE w.value ESCAPE '\\') IS NOT 1))";
    /// One page of a caller's favorited track ids matching optional album,
    /// artist, search, and played filters, driven from `catalog_user_favorites`.
    family PLAYER_FAVORITE_TRACK_PAGE = player_favorite_track_page;
    /// Count of a caller's favorited tracks matching the same filters.
    family PLAYER_FAVORITE_TRACK_COUNT = player_favorite_track_count;
    /// One page of a caller's favorited album ids matching optional artist,
    /// appears-on, search, and played filters, driven from `catalog_user_favorites`.
    family PLAYER_FAVORITE_ALBUM_PAGE = player_favorite_album_page;
    /// Count of a caller's favorited albums matching the same filters.
    family PLAYER_FAVORITE_ALBUM_COUNT = player_favorite_album_count;
    /// One page of a caller's favorited artist ids in a scope matching optional
    /// search words, driven from `catalog_user_favorites`.
    family PLAYER_FAVORITE_ARTIST_PAGE = player_favorite_artist_page;
    /// Count of a caller's favorited artists matching the same scope and search.
    family PLAYER_FAVORITE_ARTIST_COUNT = player_favorite_artist_count;
}

droppedneedle_kernel::sql_choice! {
    /// Sort orders for favorite track pages.
    pub enum FavTrackOrder {
        /// Most recently favorited first.
        FavoritedDesc,
        /// Disc and track number order.
        Disc,
        /// Title ascending.
        TitleAsc,
        /// Title descending.
        TitleDesc,
        /// Import date ascending.
        AddedAsc,
        /// Import date descending.
        AddedDesc,
        /// Release year ascending (unknown first).
        YearAsc,
        /// Release year descending (unknown last).
        YearDesc,
        /// Listener last-played ascending (unplayed first).
        LastPlayedAsc,
        /// Listener last-played descending (unplayed last).
        LastPlayedDesc,
        /// Listener play count ascending.
        PlayCountAsc,
        /// Listener play count descending.
        PlayCountDesc,
        /// Deterministic seeded shuffle.
        Shuffle,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Sort orders for favorite album pages.
    pub enum FavAlbumOrder {
        /// Most recently favorited first.
        FavoritedDesc,
        /// Title ascending.
        TitleAsc,
        /// Title descending.
        TitleDesc,
        /// Date created ascending.
        AddedAsc,
        /// Date created descending.
        AddedDesc,
        /// Release year ascending (unknown first).
        YearAsc,
        /// Release year descending (unknown last).
        YearDesc,
        /// Listener last-played ascending (unplayed first).
        LastPlayedAsc,
        /// Listener last-played descending (unplayed last).
        LastPlayedDesc,
        /// Listener play count ascending.
        PlayCountAsc,
        /// Listener play count descending.
        PlayCountDesc,
        /// Deterministic seeded shuffle.
        Shuffle,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Artist scope for Jellyfin favorite artist pages.
    pub enum FavArtistScope {
        /// Any artist with music in the library (album artist or track artist).
        All,
        /// Album artists only.
        Album,
    }
}

impl FavArtistScope {
    pub fn catalog_scope(self) -> ArtistScope {
        match self {
            Self::All => ArtistScope::WithMusic,
            Self::Album => ArtistScope::AlbumArtists,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Sort orders for favorite artist pages.
    pub enum FavArtistOrder {
        /// Most recently favorited first.
        FavoritedDesc,
        /// Name ascending.
        NameAsc,
        /// Name descending.
        NameDesc,
        /// Date added ascending.
        AddedAsc,
        /// Date added descending.
        AddedDesc,
        /// Deterministic seeded shuffle.
        Shuffle,
    }
}

fn shuffle_expr(key: &str) -> String {
    format!(
        "(((({key} * s.sa + s.sb) % 2147483647) * (({key} * s.sa + s.sb) % 2147483647)) % 2147483647 * s.sk + (({key} * s.sa + s.sb) % 2147483647)) % 2147483647"
    )
}

fn track_played_clause(played: PlayedFilter) -> &'static str {
    match played {
        PlayedFilter::Any => "",
        PlayedFilter::Played => const_format_track_played(),
        PlayedFilter::Unplayed => const_format_track_unplayed(),
    }
}

const fn const_format_track_played() -> &'static str {
    " AND (EXISTS (SELECT 1 FROM catalog_user_play_marks pm \
     INDEXED BY sqlite_autoindex_catalog_user_play_marks_1 \
     WHERE pm.user_id = fav.user_id AND pm.local_track_id = t.id \
     AND pm.marked_played_at IS NOT NULL) \
     OR EXISTS (SELECT 1 FROM library_play_history ph \
     INDEXED BY idx_play_history_user_track \
     WHERE ph.user_id = fav.user_id AND ph.local_track_id = t.id \
     AND NOT EXISTS (SELECT 1 FROM catalog_user_play_marks pu \
     INDEXED BY sqlite_autoindex_catalog_user_play_marks_1 \
     WHERE pu.user_id = fav.user_id AND pu.local_track_id = t.id \
     AND pu.marked_unplayed_at IS NOT NULL \
     AND ph.played_at / 1000 <= pu.marked_unplayed_at / 1000)))"
}

const fn const_format_track_unplayed() -> &'static str {
    " AND NOT (EXISTS (SELECT 1 FROM catalog_user_play_marks pm \
     INDEXED BY sqlite_autoindex_catalog_user_play_marks_1 \
     WHERE pm.user_id = fav.user_id AND pm.local_track_id = t.id \
     AND pm.marked_played_at IS NOT NULL) \
     OR EXISTS (SELECT 1 FROM library_play_history ph \
     INDEXED BY idx_play_history_user_track \
     WHERE ph.user_id = fav.user_id AND ph.local_track_id = t.id \
     AND NOT EXISTS (SELECT 1 FROM catalog_user_play_marks pu \
     INDEXED BY sqlite_autoindex_catalog_user_play_marks_1 \
     WHERE pu.user_id = fav.user_id AND pu.local_track_id = t.id \
     AND pu.marked_unplayed_at IS NOT NULL \
     AND ph.played_at / 1000 <= pu.marked_unplayed_at / 1000)))"
}

pub fn player_favorite_track_page(
    order: FavTrackOrder,
    played: PlayedFilter,
    keep: Keep,
) -> String {
    let seed = if order == FavTrackOrder::Shuffle {
        SHUFFLE_SEED
    } else {
        ""
    };
    let marks_join = if matches!(
        order,
        FavTrackOrder::LastPlayedAsc
            | FavTrackOrder::LastPlayedDesc
            | FavTrackOrder::PlayCountAsc
            | FavTrackOrder::PlayCountDesc
    ) {
        " LEFT JOIN catalog_user_play_marks m \
         INDEXED BY sqlite_autoindex_catalog_user_play_marks_1 \
         ON m.user_id = fav.user_id AND m.local_track_id = t.id"
    } else {
        ""
    };
    let order_sql = match order {
        FavTrackOrder::FavoritedDesc => "fav.created_at DESC, t.id ASC".to_owned(),
        FavTrackOrder::Disc => "t.disc_number ASC, t.track_number ASC, t.id ASC".to_owned(),
        FavTrackOrder::TitleAsc => "t.title_folded ASC, t.id ASC".to_owned(),
        FavTrackOrder::TitleDesc => "t.title_folded DESC, t.id DESC".to_owned(),
        FavTrackOrder::AddedAsc => "t.imported_at ASC, t.id ASC".to_owned(),
        FavTrackOrder::AddedDesc => "t.imported_at DESC, t.id DESC".to_owned(),
        FavTrackOrder::YearAsc => "t.year ASC, t.id ASC".to_owned(),
        FavTrackOrder::YearDesc => "t.year DESC, t.id DESC".to_owned(),
        FavTrackOrder::LastPlayedAsc => {
            format!("({TRACK_LAST_PLAYED} IS NOT NULL) ASC, {TRACK_LAST_PLAYED} ASC, t.id ASC")
        }
        FavTrackOrder::LastPlayedDesc => {
            format!("({TRACK_LAST_PLAYED} IS NULL) ASC, {TRACK_LAST_PLAYED} DESC, t.id DESC")
        }
        FavTrackOrder::PlayCountAsc => format!(
            "CASE WHEN {TRACK_COUNTED_PLAYS} > 0 THEN {TRACK_COUNTED_PLAYS} \
             WHEN m.marked_played_at IS NOT NULL THEN 1 ELSE 0 END ASC, t.id ASC"
        ),
        FavTrackOrder::PlayCountDesc => format!(
            "CASE WHEN {TRACK_COUNTED_PLAYS} > 0 THEN {TRACK_COUNTED_PLAYS} \
             WHEN m.marked_played_at IS NOT NULL THEN 1 ELSE 0 END DESC, t.id DESC"
        ),
        FavTrackOrder::Shuffle => format!("{}, t.search_key", shuffle_expr("t.search_key")),
    };
    format!(
        "SELECT t.id FROM {FAVORITE_TRACKS} \
         CROSS JOIN local_albums a ON a.id = t.local_album_id{seed}{marks_join} \
         WHERE +t.availability = 'indexed' AND +a.retired_into_album_id IS NULL{}{}{FAV_TRACK_FILTERS} \
         ORDER BY {order_sql} LIMIT ? OFFSET ?",
        kept_on(keep, "t.local_album_id"),
        track_played_clause(played),
    )
}

pub fn player_favorite_track_count(played: PlayedFilter, keep: Keep) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_TRACKS} \
         CROSS JOIN local_albums a ON a.id = t.local_album_id \
         WHERE +t.availability = 'indexed' AND +a.retired_into_album_id IS NULL{}{}{FAV_TRACK_FILTERS}",
        kept_on(keep, "t.local_album_id"),
        track_played_clause(played),
    )
}

fn album_plays_join(need: bool) -> &'static str {
    if need {
        " LEFT JOIN library_user_album_plays p \
         ON p.user_id = fav.user_id AND p.local_album_id = a.id"
    } else {
        ""
    }
}

fn album_played_clause(played: PlayedFilter) -> &'static str {
    match played {
        PlayedFilter::Any => "",
        PlayedFilter::Played => " AND COALESCE(p.played, 0) = 1",
        PlayedFilter::Unplayed => " AND COALESCE(p.played, 0) = 0",
    }
}

pub fn player_favorite_album_page(
    order: FavAlbumOrder,
    played: PlayedFilter,
    keep: Keep,
) -> String {
    let seed = if order == FavAlbumOrder::Shuffle {
        SHUFFLE_SEED
    } else {
        ""
    };
    let need_plays = played != PlayedFilter::Any
        || matches!(
            order,
            FavAlbumOrder::LastPlayedAsc
                | FavAlbumOrder::LastPlayedDesc
                | FavAlbumOrder::PlayCountAsc
                | FavAlbumOrder::PlayCountDesc
        );
    let order_sql = match order {
        FavAlbumOrder::FavoritedDesc => "fav.created_at DESC, a.id ASC".to_owned(),
        FavAlbumOrder::TitleAsc => "a.title_folded ASC, a.id ASC".to_owned(),
        FavAlbumOrder::TitleDesc => "a.title_folded DESC, a.id DESC".to_owned(),
        FavAlbumOrder::AddedAsc => "a.created_at ASC, a.id ASC".to_owned(),
        FavAlbumOrder::AddedDesc => "a.created_at DESC, a.id DESC".to_owned(),
        FavAlbumOrder::YearAsc => "a.year ASC, a.id ASC".to_owned(),
        FavAlbumOrder::YearDesc => "a.year DESC, a.id DESC".to_owned(),
        FavAlbumOrder::LastPlayedAsc => {
            "(p.last_played_at IS NOT NULL) ASC, p.last_played_at ASC, a.id ASC".to_owned()
        }
        FavAlbumOrder::LastPlayedDesc => {
            "(p.last_played_at IS NULL) ASC, p.last_played_at DESC, a.id DESC".to_owned()
        }
        FavAlbumOrder::PlayCountAsc => "COALESCE(p.plays, 0) ASC, a.id ASC".to_owned(),
        FavAlbumOrder::PlayCountDesc => "COALESCE(p.plays, 0) DESC, a.id DESC".to_owned(),
        FavAlbumOrder::Shuffle => format!("{}, a.rowid", shuffle_expr("a.rowid")),
    };
    format!(
        "SELECT a.id FROM {FAVORITE_ALBUMS}{seed}{} \
         WHERE {}{}{}{FAV_ALBUM_FILTERS} \
         ORDER BY {order_sql} LIMIT ? OFFSET ?",
        album_plays_join(need_plays),
        owned_album!("a"),
        kept_on(keep, "a.id"),
        album_played_clause(played),
    )
}

pub fn player_favorite_album_count(played: PlayedFilter, keep: Keep) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_ALBUMS}{} \
         WHERE {}{}{}{FAV_ALBUM_FILTERS}",
        album_plays_join(played != PlayedFilter::Any),
        owned_album!("a"),
        kept_on(keep, "a.id"),
        album_played_clause(played),
    )
}

pub fn player_favorite_artist_page(
    scope: FavArtistScope,
    order: FavArtistOrder,
    rule: MineRule,
) -> String {
    let seed = if order == FavArtistOrder::Shuffle {
        SHUFFLE_SEED
    } else {
        ""
    };
    let in_scope = artist_kept_scope(scope.catalog_scope(), rule);
    let order_sql = match order {
        FavArtistOrder::FavoritedDesc => "fav.created_at DESC, r.id ASC".to_owned(),
        FavArtistOrder::NameAsc => "r.folded_name ASC, r.id ASC".to_owned(),
        FavArtistOrder::NameDesc => "r.folded_name DESC, r.id DESC".to_owned(),
        FavArtistOrder::AddedAsc => "r.created_at ASC, r.id ASC".to_owned(),
        FavArtistOrder::AddedDesc => "r.created_at DESC, r.id DESC".to_owned(),
        FavArtistOrder::Shuffle => format!("{}, r.rowid", shuffle_expr("r.rowid")),
    };
    format!(
        "SELECT r.id FROM {FAVORITE_ARTISTS}{seed} \
         WHERE +r.retired_into_artist_id IS NULL AND {in_scope}{FAV_ARTIST_FILTERS} \
         ORDER BY {order_sql} LIMIT ? OFFSET ?"
    )
}

pub fn player_favorite_artist_count(scope: FavArtistScope, rule: MineRule) -> String {
    let in_scope = artist_kept_scope(scope.catalog_scope(), rule);
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_ARTISTS} \
         WHERE +r.retired_into_artist_id IS NULL AND {in_scope}{FAV_ARTIST_FILTERS}"
    )
}
