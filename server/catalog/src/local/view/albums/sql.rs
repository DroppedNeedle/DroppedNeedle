//! The statements of one person's album lists: lean pages and counts
//! over the slots in `view::sql`.

use super::super::sql::{
    PERSONS_ALBUMS, REMOVED_ROWS, VIEW_ALBUM_FILTER, VIEW_ALBUM_FILTER_EXISTS, ViewCountLead,
    ViewFewRemoved, ViewPageLead, ViewPageShape, ViewWalkRule, at_or_after_cte, before_cte,
    outer_key_parts,
};
use crate::local::sql::{
    FAVORITE_ALBUMS, SHUFFLE_SEED, after, album_keys, key_columns, order_by, owned_album,
};
use crate::local::stores::AlbumSort;

droppedneedle_kernel::sql! {
    /// Lean unfiltered narrowed album page: keys only, no smart CTEs or filter binds.
    family VIEW_ALBUM_PAGE = view_album_page;
    /// Lean unfiltered narrowed album page in Artist or Random order, over-fetching
    /// top rows before checking the view so high-share views avoid 10k probes.
    family VIEW_ALBUM_OVERFETCH_PAGE = view_album_overfetch_page;
    /// Lean format-filtered narrowed album page in Name order.
    family VIEW_ALBUM_FORMAT_PAGE = view_album_format_page;
    /// Lean text-search narrowed album page (no smart CTEs or null filters).
    family VIEW_ALBUM_Q_PAGE = view_album_q_page;
    /// Lean missing-tracks narrowed album page driving from the JSON id list.
    family VIEW_ALBUM_MISSING_PAGE = view_album_missing_page;
    /// Lean missing-tracks narrowed album count driving from the JSON id list.
    family VIEW_ALBUM_MISSING_COUNT = view_album_missing_count;
    /// Lean plain-toolbar filtered narrowed album page (no smart CTEs or residuals).
    family VIEW_ALBUM_FILTERED_PAGE = view_album_filtered_page;
    /// Lean plain-toolbar filtered narrowed album count (no smart CTEs or residuals).
    family VIEW_ALBUM_FILTERED_COUNT = view_album_filtered_count;
    /// Single-statement whole-library few-removal album offset page.
    family VIEW_ALBUM_FEW_REMOVED_OFFSET_PAGE = view_album_few_removed_offset_page;
    /// Lean favorite album page with mode-split view rule.
    family VIEW_FAVORITE_ALBUM_PAGE = view_favorite_album_page;
    /// Lean favorite album count with mode-split view rule.
    family VIEW_FAVORITE_ALBUM_COUNT = view_favorite_album_count;
    /// Lean unfiltered narrowed album count.
    family VIEW_ALBUM_COUNT = view_album_count;
    /// Lean unfiltered narrowed album letter counts without ORDER BY or smart CTEs.
    family VIEW_ALBUM_LETTERS = view_album_letters;
}

droppedneedle_kernel::sql_choice! {
    /// Album sorts without a covering sort index that high-share views serve
    /// by over-fetching the top catalog rows before filtering by the view.
    pub(crate) enum ViewOverfetchAlbumSort {
        Artist,
        Random,
    }
}

impl ViewOverfetchAlbumSort {
    fn sort(self) -> AlbumSort {
        match self {
            Self::Artist => AlbumSort::Artist,
            Self::Random => AlbumSort::Random,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album sorts supported by lean favorite album pages.
    pub(crate) enum ViewFavAlbumSort {
        Name,
        DateAdded,
        Year,
        Artist,
        Favorited,
    }
}

impl ViewFavAlbumSort {
    pub(crate) fn from_sort(sort: AlbumSort) -> Option<Self> {
        match sort {
            AlbumSort::Name => Some(Self::Name),
            AlbumSort::DateAdded | AlbumSort::Rediscover => Some(Self::DateAdded),
            AlbumSort::Year => Some(Self::Year),
            AlbumSort::Artist => Some(Self::Artist),
            AlbumSort::Favorited => Some(Self::Favorited),
            AlbumSort::Random | AlbumSort::ServerPlays => None,
        }
    }

    fn sort(self) -> AlbumSort {
        match self {
            Self::Name => AlbumSort::Name,
            Self::DateAdded => AlbumSort::DateAdded,
            Self::Year => AlbumSort::Year,
            Self::Artist => AlbumSort::Artist,
            Self::Favorited => AlbumSort::Favorited,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album sorts backed by a sort index for lean narrowed pages.
    pub(crate) enum ViewAlbumSort {
        Name,
        DateAdded,
        Year,
    }
}

impl ViewAlbumSort {
    pub(crate) fn from_sort(sort: AlbumSort) -> Option<Self> {
        match sort {
            AlbumSort::Name => Some(Self::Name),
            AlbumSort::DateAdded | AlbumSort::Rediscover => Some(Self::DateAdded),
            AlbumSort::Year => Some(Self::Year),
            AlbumSort::Artist
            | AlbumSort::Random
            | AlbumSort::Favorited
            | AlbumSort::ServerPlays => None,
        }
    }

    fn sort(self) -> AlbumSort {
        match self {
            Self::Name => AlbumSort::Name,
            Self::DateAdded => AlbumSort::DateAdded,
            Self::Year => AlbumSort::Year,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album sorts that carry a letter index (`Name` or `Artist`).
    pub(crate) enum ViewAlbumLetterSort {
        Name,
        Artist,
    }
}

impl ViewAlbumLetterSort {
    pub(crate) fn from_sort(sort: AlbumSort) -> Option<Self> {
        match sort {
            AlbumSort::Name => Some(Self::Name),
            AlbumSort::Artist => Some(Self::Artist),
            AlbumSort::DateAdded
            | AlbumSort::Rediscover
            | AlbumSort::Year
            | AlbumSort::Random
            | AlbumSort::Favorited
            | AlbumSort::ServerPlays => None,
        }
    }
}

/// Sort index for narrowed album catalog walks.
fn album_walk_from(sort: ViewAlbumSort, descending: bool, lead: ViewPageLead) -> &'static str {
    if !lead.is_walk() {
        return lead.albums().0;
    }
    match sort {
        ViewAlbumSort::Name => "local_albums a INDEXED BY idx_local_albums_ownership",
        ViewAlbumSort::DateAdded => "local_albums a INDEXED BY idx_local_albums_created",
        ViewAlbumSort::Year if descending => {
            "local_albums a INDEXED BY idx_local_albums_release_sort_newest"
        }
        ViewAlbumSort::Year => "local_albums a INDEXED BY idx_local_albums_release_sort_oldest",
    }
}

/// Lean unfiltered narrowed album page: pins the sort index on walk leads
/// so SQLite keeps the early-exit index walk with or without planner stats.
pub(crate) fn view_album_page(
    sort: ViewAlbumSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    let (_, view) = lead.albums();
    let from = album_walk_from(sort, shape.descending, lead);
    format!(
        "SELECT {} FROM {from} WHERE {}{view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean unfiltered narrowed album page in Artist or Random order for high-share
/// views: finds the top `LIMIT ?` catalog albums without view probes, then
/// filters only those winners by `rule` and returns `LIMIT ?`.
pub(crate) fn view_album_overfetch_page(
    sort: ViewOverfetchAlbumSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    let last = keys.len() - 1;
    let (outer_cols, outer_order) = outer_key_parts(&keys);
    let seed = if sort == ViewOverfetchAlbumSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let last_col = format!("k{last}");
    format!(
        "SELECT {outer_cols} FROM ( \
             SELECT {} FROM local_albums a{seed} WHERE {}{} ORDER BY {} LIMIT ? \
         ) p WHERE 1=1{} ORDER BY {outer_order} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
        rule.on("p", &last_col),
    )
}

droppedneedle_kernel::sql_choice! {
    /// Format match predicate for [`view_album_format_page`]: single-format
    /// chips compare `a.primary_format` directly without string concatenation.
    pub(crate) enum ViewFormatMatch {
        Equal,
        NotEqual,
        InList,
        NotInList,
    }
}

/// Lean format-filtered narrowed album page in Name order.
pub(crate) fn view_album_format_page(
    shape: ViewPageShape,
    lead: ViewPageLead,
    matcher: ViewFormatMatch,
) -> String {
    let keys = album_keys(AlbumSort::Name, shape.descending);
    let (_, view) = lead.albums();
    let from = album_walk_from(ViewAlbumSort::Name, shape.descending, lead);
    let fmt = match matcher {
        ViewFormatMatch::Equal => " AND a.primary_format = ?",
        ViewFormatMatch::NotEqual => " AND (a.primary_format IS NULL OR a.primary_format != ?)",
        ViewFormatMatch::InList => {
            " AND instr(?, ',' || COALESCE(a.primary_format, '') || ',') > 0"
        }
        ViewFormatMatch::NotInList => {
            " AND instr(?, ',' || COALESCE(a.primary_format, '') || ',') = 0"
        }
    };
    format!(
        "SELECT {} FROM {from} WHERE {}{view}{fmt}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean missing-tracks narrowed album page driving from the JSON id list via
/// primary-key lookups instead of scanning the catalog.
pub(crate) fn view_album_missing_page(
    sort: ViewAlbumSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    format!(
        "SELECT {} FROM local_albums a WHERE a.id IN (SELECT value FROM json_each(?)) AND {}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        rule.on("a", "id"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean missing-tracks narrowed album count driving from the JSON id list.
pub(crate) fn view_album_missing_count(rule: ViewWalkRule) -> String {
    format!(
        "SELECT COUNT(*) FROM local_albums a WHERE a.id IN (SELECT value FROM json_each(?)) AND {}{}",
        owned_album!("a"),
        rule.on("a", "id"),
    )
}

/// Lean text-search narrowed album page: avoids the 30-bind `VIEW_ALBUM_FILTER`
/// null checks and unused subqueries when only `q` filters the list.
pub(crate) fn view_album_q_page(
    sort: ViewAlbumSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    let (_, view) = lead.albums();
    let from = album_walk_from(sort, shape.descending, lead);
    format!(
        "SELECT {} FROM {from} WHERE {} \
         AND (a.title_folded LIKE ? ESCAPE '\\' OR a.album_artist_name_folded LIKE ? ESCAPE '\\')\
         {view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean plain-toolbar filtered narrowed album page (no smart CTEs or residual
/// rules; walks the sort index on catalog walks so `decade`/`min_tracks`/`q`/
/// `genre`/`missing_album_ids` keep early exit instead of full-table sorting).
/// When `genre_exists` is true (small `Members`/`Removed` sets against a common
/// genre), tests genre membership per album via `EXISTS` instead of scanning
/// every track in `local_track_genres`.
pub(crate) fn view_album_filtered_page(
    sort: ViewAlbumSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
    genre_exists: bool,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    let (_, view) = lead.albums();
    let from = album_walk_from(sort, shape.descending, lead);
    let filter = if genre_exists {
        VIEW_ALBUM_FILTER_EXISTS
    } else {
        VIEW_ALBUM_FILTER
    };
    format!(
        "SELECT {} FROM {from} WHERE {filter}{view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean plain-toolbar filtered narrowed album count (no smart CTEs or residuals).
pub(crate) fn view_album_filtered_count(lead: ViewPageLead, genre_exists: bool) -> String {
    let (from, view) = lead.albums();
    let filter = if genre_exists {
        VIEW_ALBUM_FILTER_EXISTS
    } else {
        VIEW_ALBUM_FILTER
    };
    format!("SELECT COUNT(*) FROM {from} WHERE {filter}{view}")
}

/// Single-statement whole-library few-removal album offset page: finds the
/// unfiltered server key `k0` at `OFFSET ?`, counts removed albums strictly
/// before `k0`, then reads `LIMIT ? OFFSET skipped` visible albums `>= k0`.
pub(crate) fn view_album_few_removed_offset_page(
    sort: ViewAlbumSort,
    descending: bool,
    _lead: ViewFewRemoved,
) -> String {
    let keys = album_keys(sort.sort(), descending);
    let (_, view) = ViewPageLead::WalkWholeNotIn.albums();
    let from = album_walk_from(sort, descending, ViewPageLead::WalkWholeNotIn);
    let before = before_cte(&keys, "k0");
    let at_or_after = at_or_after_cte(&keys, "k0");
    format!(
        "WITH k0 AS MATERIALIZED ( \
             SELECT {} FROM {from} WHERE {} ORDER BY {} LIMIT 1 OFFSET ? \
         ), skipped AS MATERIALIZED ( \
             SELECT ( \
                 SELECT COUNT(*) FROM {PERSONS_ALBUMS} \
                 WHERE {}{REMOVED_ROWS} AND ({before}) \
             ) AS n FROM k0 \
         ) \
         SELECT {} FROM {from} \
         WHERE {}{view}{at_or_after} \
         ORDER BY {} LIMIT ? OFFSET COALESCE((SELECT n FROM skipped), 0)",
        key_columns(&keys),
        owned_album!("a"),
        order_by(&keys),
        owned_album!("a"),
        key_columns(&keys),
        owned_album!("a"),
        order_by(&keys),
    )
}

/// Lean favorite album page with mode-split view rule.
pub(crate) fn view_favorite_album_page(
    sort: ViewFavAlbumSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    format!(
        "SELECT {} FROM {FAVORITE_ALBUMS} WHERE {}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        rule.on("a", "id"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean favorite album count with mode-split view rule.
pub(crate) fn view_favorite_album_count(rule: ViewWalkRule) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_ALBUMS} WHERE {}{}",
        owned_album!("a"),
        rule.on("a", "id"),
    )
}

/// Lean unfiltered narrowed album count over `Members`, `RestAlbums`, or `Removed`.
pub(crate) fn view_album_count(lead: ViewCountLead) -> String {
    let (from, view) = lead.lead().albums();
    format!(
        "SELECT COUNT(*) FROM {from} WHERE {}{view}",
        owned_album!("a")
    )
}

/// Lean unfiltered narrowed album letter counts over `Members`, `RestAlbums`,
/// or `Removed`, bucketing directly without `ORDER BY`, `ALBUM_FILTER`, or smart CTEs.
pub(crate) fn view_album_letters(sort: ViewAlbumLetterSort, lead: ViewCountLead) -> String {
    let (from, view) = lead.lead().albums();
    let col = match sort {
        ViewAlbumLetterSort::Name => "a.title_folded",
        ViewAlbumLetterSort::Artist => "COALESCE(a.album_artist_name_folded, '')",
    };
    format!(
        "SELECT CASE WHEN {col} IS NULL OR {col} < 'a' THEN 0 \
         WHEN {col} >= '{{' THEN 27 ELSE unicode({col}) - 96 END AS letter, \
         COUNT(*) AS counted FROM {from} WHERE {}{view} GROUP BY letter",
        owned_album!("a"),
    )
}
