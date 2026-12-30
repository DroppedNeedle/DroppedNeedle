//! The statements of one person's artist lists: the per-view artist
//! counts and the lean pages and totals read from them.

use super::super::sql::{
    MineRule, REMOVED_ROWS, ViewLead, ViewOffsetLead, ViewPageShape, ViewRule, ViewTally,
    ViewWalkRule,
};
use crate::local::rules::artists::sql::WebArtistScope;
use crate::local::sql::{
    FAVORITE_ARTISTS, after, artist_led_tracks_over, artist_scope_predicate, favorite_artist_keys,
    first_co_credit, key_columns, order_by, owned_album,
};
use crate::local::stores::{ArtistScope, ArtistSort};

droppedneedle_kernel::sql! {
    /// Lean unfiltered narrowed artist letter counts over `Members` or `Removed`
    /// without computing per-artist album/track sums.
    family VIEW_ARTIST_LETTERS = view_artist_letters;
    /// How many artists of a scope a player app's narrowed artist list
    /// keeps, matching the name filter (bound twice).
    family VIEW_ARTIST_OFFSET_COUNT = view_artist_offset_count;
    /// Lean unfiltered narrowed artist page in name order: skips smart CTEs and filter binds.
    family VIEW_ARTIST_BY_NAME_PAGE = view_artist_by_name_page;
    /// Lean `min_tracks >= 1` narrowed artist page in name order: skips smart CTEs
    /// and redundant view checks, short-circuiting primary albums before secondary credits.
    family VIEW_ARTIST_MIN_TRACKS_PAGE = view_artist_min_tracks_page;
    /// Top-K delta-adjusted descending count artist page for high-share complement views.
    family VIEW_ARTIST_COUNT_PAGE = view_artist_count_page;
    /// Lean favorite artist page with mode-split view rule.
    family VIEW_FAVORITE_ARTIST_PAGE = view_favorite_artist_page;
    /// Lean favorite artist scope totals `(total, led, contributors)` with mode-split view rule.
    family VIEW_FAVORITE_ARTIST_TOTALS = view_favorite_artist_totals;
    pub row FavoriteArtistTotalsRow for family [view_favorite_artist_totals] {
        total: i64,
        led: i64,
        contributors: i64,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Artist sorts supported by lean favorite artist pages.
    pub enum ViewFavArtistSort {
        Name,
        DateAdded,
        Favorited,
    }
}

impl ViewFavArtistSort {
    pub fn from_sort(sort: ArtistSort) -> Option<Self> {
        match sort {
            ArtistSort::Name => Some(Self::Name),
            ArtistSort::DateAdded => Some(Self::DateAdded),
            ArtistSort::Favorited => Some(Self::Favorited),
            ArtistSort::AlbumCount
            | ArtistSort::AppearanceCount
            | ArtistSort::MyPlays
            | ArtistSort::ServerPlays => None,
        }
    }

    fn sort(self) -> ArtistSort {
        match self {
            Self::Name => ArtistSort::Name,
            Self::DateAdded => ArtistSort::DateAdded,
            Self::Favorited => ArtistSort::Favorited,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Count-ordered artist sorts supporting top-K delta-adjusted walks.
    pub enum ViewArtistCountSort {
        AlbumCount,
        AppearanceCount,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Complement leads for top-K count-ordered artist pages (names match
    /// `ArtistTally` so the leak sentinel tests them as `Mine`).
    pub enum ViewArtistCountLead {
        LessRemoved,
        LessRestAlbums,
    }
}

impl ViewArtistCountLead {
    fn lead(self) -> ViewLead {
        match self {
            Self::LessRemoved => ViewLead::Removed,
            Self::LessRestAlbums => ViewLead::RestAlbums,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// The artists an artist list reads and the two counts it sorts and
    /// scopes by. Everyone's are the kept `library_artist_counts`. One
    /// view's are counted from its albums, or, where the other albums are
    /// fewer, are the kept counts less what those hold.
    pub enum ArtistTally {
        /// The kept counts.
        Everything,
        /// Counted from the person's own albums.
        Members,
        /// Counted from every album the person does not see.
        RestAlbums,
        /// Counted from the albums a whole-library person removed.
        Removed,
        /// Counted from every album no account's library shows.
        Nobody,
        /// The kept counts less the person's own albums.
        LessMembers,
        /// The kept counts less every album the person does not see.
        LessRestAlbums,
        /// The kept counts less the albums a whole-library person removed.
        LessRemoved,
        /// Counted song by song, from the person's own albums or from every
        /// one, for a person who does not see every song of the albums
        /// their library shows.
        MembersSongs,
        WalkSongs,
    }
}

impl ArtistTally {
    /// The artists a view counts from the albums of `tally`, or with `less`
    /// from all the others.
    pub fn of(tally: ViewTally, less: bool) -> Self {
        match (tally, less) {
            (ViewTally::Members, false) => Self::Members,
            (ViewTally::Members, true) => Self::LessMembers,
            (ViewTally::RestAlbums, false) => Self::RestAlbums,
            (ViewTally::RestAlbums, true) => Self::LessRestAlbums,
            (ViewTally::Removed, false) => Self::Removed,
            (ViewTally::Removed, true) => Self::LessRemoved,
            (ViewTally::Nobody, _) => Self::Nobody,
            (ViewTally::MembersSongs, _) => Self::MembersSongs,
            (ViewTally::WalkSongs, _) => Self::WalkSongs,
            // The artists a person lacks are those of the albums they lack.
            (ViewTally::RestSongs, _) => Self::RestAlbums,
            (ViewTally::Everything, _) => Self::Everything,
        }
    }

    /// The albums the tally counts, and whether it takes them away.
    fn counted(self) -> Option<(ViewLead, bool)> {
        match self {
            Self::Everything => None,
            Self::Members => Some((ViewLead::Members, false)),
            Self::RestAlbums => Some((ViewLead::RestAlbums, false)),
            Self::Removed => Some((ViewLead::Removed, false)),
            Self::Nobody => Some((ViewLead::Nobody, false)),
            Self::LessMembers => Some((ViewLead::Members, true)),
            Self::LessRestAlbums => Some((ViewLead::RestAlbums, true)),
            Self::LessRemoved => Some((ViewLead::Removed, true)),
            Self::MembersSongs => Some((ViewLead::MembersSongs, false)),
            Self::WalkSongs => Some((ViewLead::WalkSongs, false)),
        }
    }

    /// The albums this view's artists are credited on, as a rule.
    pub fn rule(self) -> ViewRule {
        match self {
            Self::Everything => ViewRule::Everything,
            Self::Members | Self::LessRestAlbums | Self::LessRemoved => ViewRule::Mine,
            Self::RestAlbums | Self::Removed | Self::LessMembers => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
            Self::MembersSongs | Self::WalkSongs => ViewRule::MineSongs,
        }
    }

    /// The table of artists as `s`, with the columns of
    /// `library_artist_counts` a list reads.
    pub fn table(self) -> &'static str {
        match self {
            Self::Everything => "library_artist_counts s",
            _ => "view_artists s",
        }
    }

    /// Whether this tally computes counts directly from `view_albums` (so
    /// `view_artists` carries `led_tracks` and `appear_tracks` inline).
    pub fn has_inline_tracks(self) -> bool {
        matches!(
            self,
            Self::Members
                | Self::RestAlbums
                | Self::Removed
                | Self::Nobody
                | Self::MembersSongs
                | Self::WalkSongs
        )
    }

    /// The common table expressions [`ArtistTally::table`] needs, after a
    /// statement's own. An artist leads an album as its first album artist
    /// or any other one, once; an appearance is the kept credit pair's.
    pub fn with(self) -> String {
        let Some((lead, less)) = self.counted() else {
            return String::new();
        };
        let with_tracks = !less;
        let cte = view_counts_cte(lead, true, with_tracks, ViewCountKind::Both);
        if less {
            // Every kept row leads an album or appears on one, so an
            // artist with neither left is not in this view.
            format!(
                ", {cte}, view_artists(local_artist_id, folded_name, album_count, appearance_count) AS ( \
                    SELECT c.local_artist_id, c.folded_name, \
                    c.album_count - COALESCE(v.album_count, 0), \
                    c.appearance_count - COALESCE(v.appearance_count, 0) \
                    FROM library_artist_counts c \
                    LEFT JOIN view_counts v ON v.artist_id = c.local_artist_id \
                    WHERE c.album_count > COALESCE(v.album_count, 0) \
                    OR c.appearance_count > COALESCE(v.appearance_count, 0) \
                ) "
            )
        } else {
            format!(
                ", {cte}, view_artists(local_artist_id, folded_name, album_count, appearance_count, \
                 led_tracks, appear_tracks) AS ( \
                    SELECT v.artist_id, r.folded_name, v.album_count, v.appearance_count, \
                    v.led_tracks, v.appear_tracks \
                    FROM view_counts v CROSS JOIN local_artists r ON r.id = v.artist_id \
                    WHERE r.retired_into_artist_id IS NULL \
                ) "
            )
        }
    }
}

/// Which artist-count arms [`view_counts_cte`] computes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewCountKind {
    /// Both led-album and appearance counts.
    Both,
    /// Only led-album counts (omits `library_artist_album_credits`).
    LedOnly,
    /// Only appearance counts (omits led-album arms; skips `local_albums` on `Removed`).
    AppearancesOnly,
}

/// The single definition of per-view artist album and appearance counts over
/// `lead`'s albums (`view_albums` + `view_counts` CTEs, without a leading
/// `WITH` or comma). Shared by [`ArtistTally::with`], [`view_stats_delta`],
/// and [`view_artist_count_page`] so every artist count and subtraction uses
/// the same domain rule. When `with_tracks` is true, also sums each artist's
/// led and appearance indexed tracks inline from `local_albums.indexed_track_count`
/// and `library_artist_album_credits.indexed_tracks`.
pub fn view_counts_cte(
    lead: ViewLead,
    materialize_counts: bool,
    with_tracks: bool,
    kind: ViewCountKind,
) -> String {
    let (from, clause) = lead.albums();
    let mat = if materialize_counts {
        "MATERIALIZED "
    } else {
        ""
    };
    let by_song = lead.rule() == ViewRule::MineSongs;
    let marked_cte = if by_song {
        format!("{}, ", super::super::sql::marked_albums_cte())
    } else {
        String::new()
    };
    let marked_ref = "(SELECT id FROM marked_albums)";
    let credit_expr = super::super::sql::seen_credit_tracks_with("p", marked_ref);
    let credited = if by_song {
        format!(" AND {credit_expr} > 0")
    } else {
        String::new()
    };
    if kind == ViewCountKind::AppearancesOnly {
        // `library_artist_album_credits.appearance = 1` already guarantees the
        // album is live and owned (`trg_artist_album_credits_refresh`), so
        // `Removed` can join credits directly without fetching `local_albums`.
        if lead == ViewLead::Removed {
            return format!(
                "view_counts(artist_id, album_count, appearance_count) AS {mat}( \
                    SELECT p.local_artist_id, 0, COUNT(*) FROM library_user_albums mine \
                    CROSS JOIN library_artist_album_credits p ON p.local_album_id = mine.local_album_id \
                    WHERE +p.appearance = 1{REMOVED_ROWS} \
                    GROUP BY p.local_artist_id \
                )"
            );
        }
        return format!(
            "{marked_cte}view_albums(id) AS MATERIALIZED ( \
                SELECT a.id FROM {from} WHERE {}{clause} \
            ), view_counts(artist_id, album_count, appearance_count) AS {mat}( \
                SELECT p.local_artist_id, 0, COUNT(*) FROM view_albums va \
                CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
                WHERE +p.appearance = 1{credited} GROUP BY p.local_artist_id \
            )",
            owned_album!("a"),
        );
    }
    // Song by song, an album counts the songs the person sees and an artist
    // appears where one of them credits it.
    let album_tracks = format!(
        "a.id, a.album_artist_id, {}",
        super::super::sql::seen_album_tracks_with("a", marked_ref)
    );
    let credit_tracks = format!("p.local_artist_id, 0, 1, 0, {credit_expr}");
    // An artist leads each album as its first album artist, or once at
    // its first other credit; an appearance is the kept credit pair's.
    let (album_cols, album_select, count_cols, sums, led, co_led, appears) =
        if kind == ViewCountKind::LedOnly {
            (
                "id, leader",
                "a.id, a.album_artist_id",
                "artist_id, album_count, appearance_count",
                "COUNT(*), 0",
                "",
                "",
                None,
            )
        } else if with_tracks {
            (
                "id, leader, tracks",
                if by_song {
                    album_tracks.as_str()
                } else {
                    "a.id, a.album_artist_id, a.indexed_track_count"
                },
                "artist_id, album_count, appearance_count, led_tracks, appear_tracks",
                "SUM(led), SUM(appears), SUM(led_t), SUM(app_t)",
                ", 1 AS led, 0 AS appears, va.tracks AS led_t, 0 AS app_t",
                ", 1, 0, va.tracks, 0",
                Some(if by_song {
                    credit_tracks.as_str()
                } else {
                    "p.local_artist_id, 0, 1, 0, p.indexed_tracks"
                }),
            )
        } else {
            (
                "id, leader",
                "a.id, a.album_artist_id",
                "artist_id, album_count, appearance_count",
                "SUM(led), SUM(appears)",
                ", 1 AS led, 0 AS appears",
                ", 1, 0",
                Some("p.local_artist_id, 0, 1"),
            )
        };
    let appears = appears
        .map(|cols| {
            format!(
                " UNION ALL SELECT {cols} FROM view_albums va \
                 CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
                 WHERE +p.appearance = 1{credited}"
            )
        })
        .unwrap_or_default();
    format!(
        "{marked_cte}view_albums({album_cols}) AS MATERIALIZED ( \
            SELECT {album_select} FROM {from} WHERE {}{clause} \
        ), view_counts({count_cols}) AS {mat}( \
            SELECT artist_id, {sums} FROM ( \
                SELECT va.leader AS artist_id{led} FROM view_albums va \
                UNION ALL \
                SELECT laa.local_artist_id{co_led} FROM view_albums va \
                CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
                WHERE laa.local_artist_id != va.leader AND {}{appears} \
            ) GROUP BY artist_id \
        )",
        owned_album!("a"),
        first_co_credit!("laa", "lae"),
    )
}

/// How many artists of `scope` the list at an offset keeps under `rule`
/// ([`crate::local::sql::artist_offset_page`]), matching the name filter.
pub fn view_artist_offset_count(scope: ArtistScope, rule: MineRule) -> String {
    format!(
        "SELECT COUNT(*) FROM local_artists r \
         WHERE r.retired_into_artist_id IS NULL AND ({}) \
         AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\')",
        artist_kept_scope(scope, rule)
    )
}

/// Whether artist `r` is in `scope` under `rule`, probing the materialized
/// `hidden` CTE when `hidden` is set.
pub fn artist_in_view_scope(scope: WebArtistScope, rule: ViewWalkRule, hidden: bool) -> String {
    match scope {
        WebArtistScope::AlbumArtists => rule.leads_on("r.id", hidden),
        WebArtistScope::Contributors => rule.appears_on("r.id", hidden),
        WebArtistScope::All => format!(
            "({} OR {})",
            rule.leads_on("r.id", hidden),
            rule.appears_on("r.id", hidden)
        ),
    }
}

/// Lean unfiltered narrowed artist letter counts over `Members` or `Removed`:
/// deduplicates artist ids across the view's albums directly instead of summing
/// album/appearance/track counts in `ArtistTally`.
pub fn view_artist_letters(scope: WebArtistScope, lead: ViewOffsetLead) -> String {
    let (from, clause) = lead.lead().albums();
    let artists = match scope {
        WebArtistScope::AlbumArtists => {
            "SELECT va.leader FROM view_albums va \
             UNION \
             SELECT laa.local_artist_id FROM view_albums va \
             CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id"
        }
        WebArtistScope::Contributors => {
            "SELECT DISTINCT p.local_artist_id FROM view_albums va \
             CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
             WHERE +p.appearance = 1"
        }
        WebArtistScope::All => {
            "SELECT va.leader FROM view_albums va \
             UNION \
             SELECT laa.local_artist_id FROM view_albums va \
             CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
             UNION \
             SELECT p.local_artist_id FROM view_albums va \
             CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
             WHERE +p.appearance = 1"
        }
    };
    format!(
        "WITH view_albums(id, leader) AS MATERIALIZED ( \
             SELECT a.id, a.album_artist_id FROM {from} WHERE {}{clause} \
         ), artists(id) AS ({artists}) \
         SELECT CASE WHEN r.folded_name IS NULL OR r.folded_name < 'a' THEN 0 \
                WHEN r.folded_name >= '{{' THEN 27 ELSE unicode(r.folded_name) - 96 END AS letter, \
                COUNT(*) AS counted \
         FROM artists ar CROSS JOIN local_artists r ON r.id = ar.id \
         WHERE r.retired_into_artist_id IS NULL GROUP BY letter",
        owned_album!("a"),
    )
}

/// Lean unfiltered narrowed artist page in name order: walks
/// `idx_local_artists_folded` directly without joining `library_artist_counts`
/// or smart CTEs.
pub fn view_artist_by_name_page(
    scope: WebArtistScope,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = favorite_artist_keys(ArtistSort::Name, shape.descending);
    let hidden = rule == ViewWalkRule::WalkWholeNotIn && scope != WebArtistScope::Contributors;
    let with = match rule.hidden_cte() {
        Some(cte) if hidden => format!("WITH {cte} "),
        _ => String::new(),
    };
    let in_view = artist_in_view_scope(scope, rule, hidden);
    format!(
        "{with}SELECT {} FROM local_artists r INDEXED BY idx_local_artists_folded \
         WHERE r.retired_into_artist_id IS NULL AND {in_view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean favorite artist page with mode-split view rule, checking only the
/// user's favorited artists instead of materializing `ArtistTally`.
pub fn view_favorite_artist_page(
    scope: WebArtistScope,
    sort: ViewFavArtistSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = favorite_artist_keys(sort.sort(), shape.descending);
    let in_view = artist_in_view_scope(scope, rule, false);
    format!(
        "SELECT {} FROM {FAVORITE_ARTISTS} \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id \
         WHERE {in_view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean favorite artist `(total, led, contributors)` counts with mode-split
/// view rule, checking only the user's favorited artists.
pub fn view_favorite_artist_totals(rule: ViewWalkRule) -> String {
    let leads = rule.leads();
    let appears = rule.appears();
    format!(
        "SELECT COUNT(*) AS total, \
                COALESCE(SUM(leads_flag), 0) AS led, \
                COALESCE(SUM(appears_flag), 0) AS contributors \
         FROM ( \
             SELECT ({leads}) AS leads_flag, ({appears}) AS appears_flag \
             FROM {FAVORITE_ARTISTS} \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id \
         ) WHERE leads_flag OR appears_flag"
    )
}

/// Lean `min_tracks >= 1` narrowed artist page in name order: walks
/// `idx_local_artists_folded` without smart CTEs or redundant `leads`/`appears`
/// re-checks (having `> ?` tracks with `? >= 0` already guarantees the artist
/// is in view and scope), and short-circuits primary-led album sums before
/// touching `local_album_artists`.
pub fn view_artist_min_tracks_page(
    scope: WebArtistScope,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = favorite_artist_keys(ArtistSort::Name, shape.descending);
    let owned_mla = owned_album!("mla");
    let rule_mla = rule.on("mla", "id");
    let (with_cte, marked_ref) = if rule.by_song() {
        (
            format!("WITH {} ", super::super::sql::marked_albums_cte()),
            "(SELECT id FROM marked_albums)",
        )
    } else {
        (String::new(), "")
    };
    let rule_map = if rule.by_song() {
        rule.on_credit_marked("map", false, marked_ref)
    } else {
        rule.on_credit("map", false)
    };
    let tracks_mla = if rule.by_song() {
        rule.album_tracks_marked("mla", marked_ref)
    } else {
        rule.album_tracks("mla")
    };
    let tracks_map = if rule.by_song() {
        rule.credit_tracks_marked("map", marked_ref)
    } else {
        rule.credit_tracks("map")
    };
    let co_led = artist_led_tracks_over(
        "r.id",
        |album| {
            if rule.by_song() {
                rule.album_tracks_marked(album, marked_ref)
            } else {
                rule.album_tracks(album)
            }
        },
        &rule_mla,
        &rule.on("mlb", "id"),
    );
    let led = || {
        format!(
            "(s.album_count > 0 AND ( \
                (SELECT COALESCE(SUM({tracks_mla}), 0) FROM local_albums mla \
                 INDEXED BY idx_local_albums_artist_id \
                 WHERE mla.album_artist_id = r.id AND {owned_mla}{rule_mla}) > ? \
                OR (EXISTS (SELECT 1 FROM local_album_artists mlaa \
                    INDEXED BY idx_local_album_artists_reverse \
                    WHERE mlaa.local_artist_id = r.id) \
                    AND {co_led}) \
             ))"
        )
    };
    let app = || {
        format!(
            "(s.appearance_count > 0 AND (SELECT COALESCE(SUM({tracks_map}), 0) \
              FROM library_artist_album_credits map WHERE map.local_artist_id = r.id \
              AND map.live = 1 AND map.appearance = 1{rule_map}) > ?)"
        )
    };
    let pred = match scope {
        WebArtistScope::AlbumArtists => led(),
        WebArtistScope::Contributors => app(),
        WebArtistScope::All => format!("({} OR {})", led(), app()),
    };
    format!(
        "{with_cte}SELECT {} FROM local_artists r INDEXED BY idx_local_artists_folded \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id \
         WHERE {pred}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Top-K descending count-ordered artist candidates for high-share complement
/// views (`LessRemoved` / `LessRestAlbums`), supporting all scopes and both
/// page 1 and cursor-resumed pages (`after_cursor = true`). Returns only
/// visible rows `(is_top, adj_count, folded_name, artist_id, raw_count)` in
/// raw index order for the `is_top = 1` arm so the caller tracks the last
/// visible raw bound, sorts the `<= cap` candidates in Rust, and falls back to
/// `ArtistTally` if fewer than `limit + 1` rows beat that bound.
pub fn view_artist_count_page(
    scope: WebArtistScope,
    sort: ViewArtistCountSort,
    after_cursor: bool,
    lead: ViewArtistCountLead,
) -> String {
    let (index, neg_col, count_col) = match sort {
        ViewArtistCountSort::AlbumCount => (
            "idx_artist_counts_albums_desc",
            "c.album_count_neg",
            "album_count",
        ),
        ViewArtistCountSort::AppearanceCount => (
            "idx_artist_counts_appearances_desc",
            "c.appearance_count_neg",
            "appearance_count",
        ),
    };
    let (top_scope, outer_scope, outer_scope_c, count_kind) = match (scope, sort) {
        (WebArtistScope::All | WebArtistScope::AlbumArtists, ViewArtistCountSort::AlbumCount) => (
            "c.album_count_neg < 0",
            "t.album_count > COALESCE(v.album_count, 0)",
            "c.album_count > v.album_count",
            ViewCountKind::LedOnly,
        ),
        (
            WebArtistScope::All | WebArtistScope::Contributors,
            ViewArtistCountSort::AppearanceCount,
        ) => (
            "c.appearance_count_neg < 0",
            "t.appearance_count > COALESCE(v.appearance_count, 0)",
            "c.appearance_count > v.appearance_count",
            ViewCountKind::AppearancesOnly,
        ),
        (WebArtistScope::AlbumArtists, ViewArtistCountSort::AppearanceCount) => (
            "+c.album_count > 0",
            "t.album_count > COALESCE(v.album_count, 0)",
            "c.album_count > v.album_count",
            ViewCountKind::Both,
        ),
        (WebArtistScope::Contributors, ViewArtistCountSort::AlbumCount) => (
            "+c.appearance_count > 0",
            "t.appearance_count > COALESCE(v.appearance_count, 0)",
            "c.appearance_count > v.appearance_count",
            ViewCountKind::Both,
        ),
    };
    let cte = view_counts_cte(lead.lead(), after_cursor, false, count_kind);
    // When `count_kind != Both`, every column `t` needs (`local_artist_id`,
    // `folded_name`, `-neg_col = count_col`, and `c.album_count` on
    // `idx_artist_counts_appearances_desc`) is covered by `{index}`, avoiding
    // table heap lookups for all `cap` rows.
    let (inner_cols, adj_expr, raw_expr, top_outer_scope, top_has_led, union_has_led) =
        match count_kind {
            ViewCountKind::LedOnly => (
                format!("c.local_artist_id, c.folded_name, -{neg_col} AS cnt"),
                format!("t.cnt - COALESCE(v.{count_col}, 0)"),
                "t.cnt".to_owned(),
                format!("t.cnt > COALESCE(v.{count_col}, 0)"),
                "1",
                "1",
            ),
            ViewCountKind::AppearancesOnly => (
                format!(
                    "c.local_artist_id, c.folded_name, -{neg_col} AS cnt, \
                     c.album_count > 0 AS has_led"
                ),
                format!("t.cnt - COALESCE(v.{count_col}, 0)"),
                "t.cnt".to_owned(),
                format!("t.cnt > COALESCE(v.{count_col}, 0)"),
                "t.has_led",
                "c.album_count > 0",
            ),
            ViewCountKind::Both => (
                "c.local_artist_id, c.folded_name, c.album_count, c.appearance_count".to_owned(),
                format!("t.{count_col} - COALESCE(v.{count_col}, 0)"),
                format!("t.{count_col}"),
                outer_scope.to_owned(),
                "t.album_count > 0",
                "c.album_count > 0",
            ),
        };
    if !after_cursor {
        return format!(
            "WITH {cte} \
             SELECT 1 AS is_top, \
                    {adj_expr} AS k0, \
                    t.folded_name AS k1, \
                    t.local_artist_id AS k2, \
                    {raw_expr} AS raw_k0, \
                    {top_has_led} AS has_led \
             FROM ( \
                 SELECT {inner_cols} \
                 FROM library_artist_counts c INDEXED BY {index} \
                 WHERE {top_scope} \
                 ORDER BY {neg_col} ASC, c.folded_name ASC, c.local_artist_id ASC \
                 LIMIT ? \
             ) t \
             LEFT JOIN view_counts v ON v.artist_id = t.local_artist_id \
             WHERE {top_outer_scope}"
        );
    }
    format!(
        "WITH {cte}, cur(neg, name, id) AS ( \
             SELECT ?, ?, ? \
         ) \
         SELECT 1 AS is_top, \
                {adj_expr} AS k0, \
                t.folded_name AS k1, \
                t.local_artist_id AS k2, \
                {raw_expr} AS raw_k0, \
                {top_has_led} AS has_led \
         FROM ( \
             SELECT {inner_cols} \
             FROM library_artist_counts c INDEXED BY {index} \
             WHERE {neg_col} >= (SELECT neg FROM cur) \
               AND ({neg_col}, c.folded_name, c.local_artist_id) > (SELECT neg, name, id FROM cur) \
               AND {top_scope} \
             ORDER BY {neg_col} ASC, c.folded_name ASC, c.local_artist_id ASC \
             LIMIT ? \
         ) t \
         LEFT JOIN view_counts v ON v.artist_id = t.local_artist_id \
         WHERE {top_outer_scope} \
         UNION ALL \
         SELECT 0 AS is_top, \
                c.{count_col} - v.{count_col} AS k0, \
                c.folded_name AS k1, \
                c.local_artist_id AS k2, \
                c.{count_col} AS raw_k0, \
                {union_has_led} AS has_led \
         FROM cur CROSS JOIN view_counts v \
         CROSS JOIN library_artist_counts c ON c.local_artist_id = v.artist_id \
         WHERE ({neg_col}, c.folded_name, c.local_artist_id) <= (cur.neg, cur.name, cur.id) \
           AND {top_scope} \
           AND ({outer_scope_c}) \
           AND (-(c.{count_col} - v.{count_col}), c.folded_name, c.local_artist_id) \
               > (cur.neg, cur.name, cur.id)"
    )
}

/// Artist `r` is in `scope` on the albums `rule` keeps.
pub fn artist_kept_scope(scope: ArtistScope, rule: MineRule) -> String {
    match rule {
        MineRule::Everything => artist_scope_predicate(scope),
        _ => artist_in_view_scope(WebArtistScope::from_scope(scope), rule.walk(), false),
    }
}
