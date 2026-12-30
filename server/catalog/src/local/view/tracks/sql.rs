//! The statements of one person's track lists: lean pages, counts,
//! letters and random picks over the slots in `view::sql`.

use droppedneedle_kernel::db::statement::ListLen;

use super::super::sql::{
    PERSONS_TRACKS, REMOVED_ROWS, ViewCountLead, ViewFewRemoved, ViewLead, ViewOffsetLead,
    ViewPageLead, ViewPageShape, ViewTally, ViewWalkRule, at_or_after_cte, before_cte,
    hydrate_track_page, outer_key_parts,
};
use super::super::tallies::sql::tally_tracks_from;
use crate::local::sql::{
    FAVORITE_TRACKS, LIVE_TRACK_WALK, TRACK_COLUMNS, TRACK_LOOKUPS, TRACK_SCOPE, after,
    key_columns, order_by, owned_album, track_codec, track_keys, track_words,
};
use crate::local::stores::TrackSort;

droppedneedle_kernel::sql! {
    /// Lean unfiltered narrowed track page: single-query subquery hydration.
    family VIEW_TRACK_PAGE = view_track_page;
    /// Lean unfiltered narrowed track offset key lookup (no smart CTEs).
    family VIEW_TRACK_KEY_AT = view_track_key_at;
    /// Single-statement whole-library few-removal track offset page.
    family VIEW_TRACK_FEW_REMOVED_OFFSET_PAGE = view_track_few_removed_offset_page;
    /// Single-pass offset track page for album-driven `Members|Removed` leads.
    family VIEW_TRACK_OFFSET_PAGE = view_track_offset_page;
    /// Lean format-filtered narrowed track page: single-query subquery hydration.
    family VIEW_TRACK_FORMAT_PAGE = view_track_format_page;
    /// Lean FTS word-search narrowed track page driving from `local_tracks_fts`.
    family VIEW_TRACK_WORDS_PAGE = view_track_words_page;
    /// Lean FTS word-search narrowed track count driving from `local_tracks_fts`.
    family VIEW_TRACK_WORDS_COUNT = view_track_words_count;
    /// Lean favorite track page with mode-split view rule.
    family VIEW_FAVORITE_TRACK_PAGE = view_favorite_track_page;
    /// Lean favorite track count with mode-split view rule.
    family VIEW_FAVORITE_TRACK_COUNT = view_favorite_track_count;
    /// Lean single-genre seeded narrowed track page: single-query subquery hydration.
    family VIEW_GENRE_SEEDED_TRACK_PAGE = view_genre_seeded_track_page;
    /// Lean single-genre catalog-walk narrowed track page: single-query subquery hydration.
    family VIEW_GENRE_TRACK_WALK = view_genre_track_walk;
    /// Lean unfiltered narrowed track count summing `local_albums.indexed_track_count`.
    family VIEW_TRACK_COUNT = view_track_count;
    /// Lean unfiltered narrowed track letter counts over `Members|RestAlbums|Removed`.
    family VIEW_TRACK_LETTERS = view_track_letters;
    /// Streamable tracks picked at random, of any year or of some.
    family VIEW_RANDOM_TRACKS = view_random_tracks;
    family VIEW_RANDOM_YEAR_TRACKS = view_random_year_tracks;
    /// Every streamable track a view keeps, by its search key, in a player
    /// order: the checkpoints of deep pages over the whole library and
    /// narrowed views.
    family VIEW_TRACK_MARKS = view_track_marks;
    /// A player page in a player order from a checkpoint's track (its
    /// search key), at an offset counted from it, for the whole library
    /// and narrowed views.
    family VIEW_TRACKS_FROM = view_tracks_from;
}

droppedneedle_kernel::sql_choice! {
    /// The player orders a deep page starts from a checkpoint in, over the
    /// whole library or a narrowed view.
    pub enum CheckpointOrder {
        /// Insertion order: by search key.
        Natural,
        /// By title, ids breaking ties.
        Title,
    }
}

impl CheckpointOrder {
    /// The page's filter before the view and its `ORDER BY`, as the player
    /// page in this order has them.
    fn walk(self) -> (&'static str, &'static str) {
        match self {
            Self::Natural => ("+t.availability = 'indexed'", "t.search_key ASC"),
            Self::Title => ("t.availability = 'indexed'", "t.title_folded ASC, t.id ASC"),
        }
    }
}

/// The search key of every streamable track `rule` keeps, in `order`.
pub fn view_track_marks(order: CheckpointOrder, rule: ViewWalkRule) -> String {
    let (live, by) = order.walk();
    format!(
        "SELECT t.search_key FROM local_tracks t WHERE {live}{} ORDER BY {by}",
        rule.on_track("t")
    )
}

/// A page of the streamable tracks `rule` keeps in `order`, from the track
/// with search key `?` on. Binds: that key, limit, offset.
pub fn view_tracks_from(order: CheckpointOrder, rule: ViewWalkRule) -> String {
    let (live, by) = order.walk();
    let from = match order {
        CheckpointOrder::Natural => "t.search_key >= ?",
        CheckpointOrder::Title => {
            "(t.title_folded, t.id) >= (SELECT c.title_folded, c.id FROM local_tracks c \
             WHERE c.search_key = ?)"
        }
    };
    format!(
        "SELECT t.id FROM local_tracks t WHERE {live}{} AND {from} ORDER BY {by} LIMIT ? OFFSET ?",
        rule.on_track("t")
    )
}

droppedneedle_kernel::sql_choice! {
    /// Track sorts supported by lean favorite track pages.
    pub enum ViewFavTrackSort {
        Title,
        DateAdded,
        Album,
        Artist,
        Favorited,
    }
}

impl ViewFavTrackSort {
    pub fn from_sort(sort: TrackSort) -> Option<Self> {
        match sort {
            TrackSort::Title => Some(Self::Title),
            TrackSort::DateAdded => Some(Self::DateAdded),
            TrackSort::Album => Some(Self::Album),
            TrackSort::Artist => Some(Self::Artist),
            TrackSort::Favorited => Some(Self::Favorited),
            TrackSort::Random | TrackSort::ServerPlays => None,
        }
    }

    fn sort(self) -> TrackSort {
        match self {
            Self::Title => TrackSort::Title,
            Self::DateAdded => TrackSort::DateAdded,
            Self::Album => TrackSort::Album,
            Self::Artist => TrackSort::Artist,
            Self::Favorited => TrackSort::Favorited,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Track sorts backed by a sort index for lean narrowed pages.
    pub enum ViewTrackSort {
        Title,
        DateAdded,
        Album,
        Artist,
    }
}

impl ViewTrackSort {
    pub fn from_sort(sort: TrackSort) -> Option<Self> {
        match sort {
            TrackSort::Title => Some(Self::Title),
            TrackSort::DateAdded => Some(Self::DateAdded),
            TrackSort::Album => Some(Self::Album),
            TrackSort::Artist => Some(Self::Artist),
            TrackSort::Random | TrackSort::Favorited | TrackSort::ServerPlays => None,
        }
    }

    fn sort(self) -> TrackSort {
        match self {
            Self::Title => TrackSort::Title,
            Self::DateAdded => TrackSort::DateAdded,
            Self::Album => TrackSort::Album,
            Self::Artist => TrackSort::Artist,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Track sorts that carry a letter index (`Title`, `Artist`, or `Album`).
    pub enum ViewTrackLetterSort {
        Title,
        Artist,
        Album,
    }
}

impl ViewTrackLetterSort {
    pub fn from_sort(sort: TrackSort) -> Option<Self> {
        match sort {
            TrackSort::Title => Some(Self::Title),
            TrackSort::Artist => Some(Self::Artist),
            TrackSort::Album => Some(Self::Album),
            TrackSort::DateAdded
            | TrackSort::Random
            | TrackSort::Favorited
            | TrackSort::ServerPlays => None,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// How suggestions pick tracks at random from a person's view.
    pub enum RandomPick {
        /// Any track of the person's own albums.
        Members,
        /// A track of theirs from some years.
        MembersOfYears,
        /// Any streamable track of the person's own albums (player apps).
        PlayerMembers,
        /// Any track of a whole-library person's removed albums.
        Removed,
        /// A track of their removed albums from some years.
        RemovedOfYears,
        /// [`Self::Members`], [`Self::MembersOfYears`] and
        /// [`Self::PlayerMembers`] for a person who does not see every song
        /// of their albums.
        MembersSongs,
        MembersSongsOfYears,
        PlayerMembersSongs,
    }
}

/// Lean unfiltered narrowed track letter counts over `Members`, `RestAlbums`,
/// or `Removed`, checking `owned_album!` once per album via `tally_tracks_from`
/// and bucketing directly without `ORDER BY`, `TRACK_FILTER`, or smart CTEs.
pub fn view_track_letters(sort: ViewTrackLetterSort, lead: ViewCountLead) -> String {
    let tally = match lead {
        ViewCountLead::Members => ViewTally::Members,
        ViewCountLead::RestAlbums => ViewTally::RestAlbums,
        ViewCountLead::Removed => ViewTally::Removed,
    };
    let (from, where_clause) = tally_tracks_from(tally);
    let col = match sort {
        ViewTrackLetterSort::Title => "t.title_folded",
        ViewTrackLetterSort::Artist => "COALESCE(t.artist_name_folded, '')",
        ViewTrackLetterSort::Album => "t.album_title_folded",
    };
    format!(
        "SELECT CASE WHEN {col} IS NULL OR {col} < 'a' THEN 0 \
         WHEN {col} >= '{{' THEN 27 ELSE unicode({col}) - 96 END AS letter, \
         COUNT(*) AS counted FROM {from} WHERE {where_clause} GROUP BY letter"
    )
}

/// Sort index for narrowed track catalog walks.
fn track_walk_from(sort: ViewTrackSort, lead: ViewPageLead) -> &'static str {
    if !lead.is_walk() {
        return lead.tracks().0;
    }
    match sort {
        ViewTrackSort::Title => "local_tracks t INDEXED BY idx_local_tracks_availability_title",
        ViewTrackSort::DateAdded => "local_tracks t INDEXED BY idx_local_tracks_recent",
        ViewTrackSort::Album => "local_tracks t INDEXED BY idx_local_tracks_album_order_folded",
        ViewTrackSort::Artist => "local_tracks t INDEXED BY idx_local_tracks_artist_order",
    }
}

/// Lean unfiltered narrowed track page: on monotonic index walks, joins
/// [`TRACK_LOOKUPS`] directly after filtering `t` (no subquery materialization,
/// duplicate `local_tracks` seeks, or outer re-sort); on `Members`/`Removed`
/// or mixed-direction descending sorts, hydrates only the `LIMIT` winners.
pub fn view_track_page(sort: ViewTrackSort, shape: ViewPageShape, lead: ViewPageLead) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let monotonic_walk = lead.is_walk()
        && (!shape.descending || matches!(sort, ViewTrackSort::Title | ViewTrackSort::DateAdded));
    if monotonic_walk {
        let (_, view) = lead.tracks();
        let from = track_walk_from(sort, lead);
        return format!(
            "SELECT {TRACK_COLUMNS}, {} FROM {from} {TRACK_LOOKUPS} \
             WHERE t.availability = 'indexed'{view} AND tal.retired_into_album_id IS NULL{} \
             ORDER BY {} LIMIT ?",
            key_columns(&keys),
            after(&keys, shape.after_cursor),
            order_by(&keys),
        );
    }
    let (from, where_clause) = match lead {
        ViewPageLead::Members => tally_tracks_from(ViewTally::Members),
        ViewPageLead::Removed => tally_tracks_from(ViewTally::Removed),
        _ => {
            let (_, view) = lead.tracks();
            (
                track_walk_from(sort, lead).to_owned(),
                format!("{LIVE_TRACK_WALK}{view}"),
            )
        }
    };
    let inner = format!(
        "SELECT {} FROM {from} WHERE {where_clause}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean unfiltered narrowed track offset key lookup (no smart CTEs).
pub fn view_track_key_at(sort: ViewTrackSort, descending: bool, lead: ViewPageLead) -> String {
    let keys = track_keys(sort.sort(), descending);
    let (_, view) = lead.tracks();
    let from = track_walk_from(sort, lead);
    format!(
        "SELECT {} FROM {from} WHERE {LIVE_TRACK_WALK}{view} ORDER BY {} LIMIT ? OFFSET ?",
        key_columns(&keys),
        order_by(&keys),
    )
}

/// Single-statement whole-library few-removal track offset page: finds the
/// unfiltered server key `k0` at `OFFSET ?` on the covering sort index (zero
/// filter predicates), counts removed tracks strictly before `k0`, then reads
/// `LIMIT ? OFFSET skipped` visible tracks `>= k0` and hydrates only the page.
pub fn view_track_few_removed_offset_page(
    sort: ViewTrackSort,
    descending: bool,
    _lead: ViewFewRemoved,
) -> String {
    let keys = track_keys(sort.sort(), descending);
    let (_, view) = ViewPageLead::WalkWholeNotIn.tracks();
    let from = track_walk_from(sort, ViewPageLead::WalkWholeNotIn);
    let before = before_cte(&keys, "k0");
    let at_or_after = at_or_after_cte(&keys, "k0");
    let (outer_keys, outer_order) = outer_key_parts(&keys);
    format!(
        "WITH k0 AS MATERIALIZED ( \
             SELECT {} FROM {from} WHERE {LIVE_TRACK_WALK} ORDER BY {} LIMIT 1 OFFSET ? \
         ), skipped AS MATERIALIZED ( \
             SELECT ( \
                 SELECT COUNT(*) FROM {PERSONS_TRACKS} \
                 WHERE {LIVE_TRACK_WALK}{REMOVED_ROWS} AND ({before}) \
             ) AS n FROM k0 \
         ), p AS ( \
             SELECT t.rowid AS _rid, {} FROM {from} \
             WHERE {LIVE_TRACK_WALK}{view}{at_or_after} \
             ORDER BY {} LIMIT ? OFFSET COALESCE((SELECT n FROM skipped), 0) \
         ) \
         SELECT {TRACK_COLUMNS}, {outer_keys} FROM p \
         CROSS JOIN local_tracks t ON t.rowid = p._rid {TRACK_LOOKUPS} \
         ORDER BY {outer_order}",
        key_columns(&keys),
        order_by(&keys),
        key_columns(&keys),
        order_by(&keys),
    )
}

/// Single-pass offset track page for `Members` or `Removed`: sorts the
/// person's tracks once with `LIMIT ? OFFSET ?` and hydrates only the page.
pub fn view_track_offset_page(
    sort: ViewTrackSort,
    descending: bool,
    lead: ViewOffsetLead,
) -> String {
    let keys = track_keys(sort.sort(), descending);
    let (from, view) = lead.lead().tracks();
    let inner = format!(
        "SELECT {} FROM {from} WHERE {LIVE_TRACK_WALK}{view} ORDER BY {} LIMIT ? OFFSET ?",
        key_columns(&keys),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean format-filtered narrowed track page (`without = false` keeps formats
/// in the comma-wrapped list; `without = true` excludes them).
pub fn view_track_format_page(
    sort: ViewTrackSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
    without: bool,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let fmt = if without {
        format!(
            " AND instr(?, ',' || LOWER({}) || ',') = 0",
            track_codec!("t")
        )
    } else {
        format!(
            " AND instr(?, ',' || LOWER({}) || ',') > 0",
            track_codec!("t")
        )
    };
    let monotonic_walk = lead.is_walk()
        && (!shape.descending || matches!(sort, ViewTrackSort::Title | ViewTrackSort::DateAdded));
    if monotonic_walk {
        let (_, view) = lead.tracks();
        let from = track_walk_from(sort, lead);
        return format!(
            "SELECT {TRACK_COLUMNS}, {} FROM {from} {TRACK_LOOKUPS} \
             WHERE {LIVE_TRACK_WALK}{view}{fmt}{} ORDER BY {} LIMIT ?",
            key_columns(&keys),
            after(&keys, shape.after_cursor),
            order_by(&keys),
        );
    }
    let (from, where_clause) = match lead {
        ViewPageLead::Members => tally_tracks_from(ViewTally::Members),
        ViewPageLead::Removed => tally_tracks_from(ViewTally::Removed),
        _ => {
            let (_, view) = lead.tracks();
            (
                track_walk_from(sort, lead).to_owned(),
                format!("{LIVE_TRACK_WALK}{view}"),
            )
        }
    };
    let inner = format!(
        "SELECT {} FROM {from} WHERE {where_clause}{fmt}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean FTS word-search narrowed track page: drives straight from
/// `local_tracks_fts` via `track_words(short)` and checks the view with a
/// mode-split rule instead of `CROSS JOIN`ing from `library_user_albums`.
pub fn view_track_words_page(
    short: ListLen,
    sort: ViewTrackSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let inner = format!(
        "SELECT {} FROM local_tracks t WHERE +{}{TRACK_SCOPE}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        track_words(short),
        rule.on_track("t"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean FTS word-search narrowed track count driving from `local_tracks_fts`.
pub fn view_track_words_count(short: ListLen, rule: ViewWalkRule) -> String {
    format!(
        "SELECT COUNT(*) FROM local_tracks t WHERE +{}{TRACK_SCOPE}{}",
        track_words(short),
        rule.on_track("t"),
    )
}

/// Lean favorite track page with mode-split view rule.
pub fn view_favorite_track_page(
    sort: ViewFavTrackSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let inner = format!(
        "SELECT {} FROM {FAVORITE_TRACKS} WHERE +{LIVE_TRACK_WALK}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        rule.on_track("t"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean favorite track count with mode-split view rule.
pub fn view_favorite_track_count(rule: ViewWalkRule) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_TRACKS} WHERE {LIVE_TRACK_WALK}{}",
        rule.on_track("t"),
    )
}

/// Lean single-genre seeded narrowed track page: drives straight from
/// `local_track_genres` without the 7-way smart seed UNION, residual CTE, or
/// redundant genre re-check, then hydrates only the `LIMIT` winners.
pub fn view_genre_seeded_track_page(
    sort: ViewTrackSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let inner = format!(
        "SELECT {} FROM local_track_genres g INDEXED BY idx_local_track_genres_folded \
         CROSS JOIN local_tracks t ON t.id = g.local_track_id \
         WHERE g.folded_name = ? AND +{LIVE_TRACK_WALK}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        rule.on_track("t"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean single-genre catalog-walk narrowed track page: skips smart CTEs and
/// unused toolbar filters, then hydrates only the `LIMIT` winners. For
/// `Members|Removed`, scans covering `idx_local_tracks_album_order` and tests
/// `local_track_genres` before joining `local_tracks` so non-matching tracks
/// never fetch wide heap rows; `LIMIT 1` keeps the correlated PK probe without
/// a post-ANALYZE Bloom filter.
pub fn view_genre_track_walk(
    sort: ViewTrackSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let (_, view) = lead.tracks();
    let inner = if lead.is_walk() {
        let from = track_walk_from(sort, lead);
        format!(
            "SELECT {} FROM {from} WHERE {LIVE_TRACK_WALK} \
             AND EXISTS (SELECT 1 FROM local_track_genres g \
             WHERE g.local_track_id = t.id AND g.folded_name = ? LIMIT 1){view}{} \
             ORDER BY {} LIMIT ?",
            key_columns(&keys),
            after(&keys, shape.after_cursor),
            order_by(&keys),
        )
    } else {
        format!(
            "SELECT {} FROM library_user_albums mine \
             CROSS JOIN local_tracks tid INDEXED BY idx_local_tracks_album_order \
             ON tid.local_album_id = mine.local_album_id \
             CROSS JOIN local_tracks t ON t.id = tid.id \
             WHERE +{LIVE_TRACK_WALK}{view} \
             AND EXISTS (SELECT 1 FROM local_track_genres g \
             WHERE g.local_track_id = tid.id AND g.folded_name = ? LIMIT 1){} \
             ORDER BY {} LIMIT ?",
            key_columns(&keys),
            after(&keys, shape.after_cursor),
            order_by(&keys),
        )
    };
    hydrate_track_page(&keys, &inner)
}

/// Lean unfiltered narrowed track count over `Members`, `RestAlbums`, or
/// `Removed`, summing trigger-kept `local_albums.indexed_track_count`.
pub fn view_track_count(lead: ViewCountLead) -> String {
    let (from, view) = lead.lead().albums();
    format!(
        "SELECT COALESCE(SUM(a.indexed_track_count), 0) FROM {from} WHERE {}{view}",
        owned_album!("a"),
    )
}

/// Random tracks from the person's own or removed albums (all years, or `t.year BETWEEN ? AND ?`).
pub fn view_random_tracks(pick: RandomPick) -> String {
    let (lead, live, years) = match pick {
        RandomPick::Members => (ViewLead::Members, LIVE_TRACK_WALK, ""),
        RandomPick::MembersOfYears => (
            ViewLead::Members,
            LIVE_TRACK_WALK,
            " AND t.year BETWEEN ? AND ?",
        ),
        RandomPick::PlayerMembers => (ViewLead::Members, "t.availability = 'indexed'", ""),
        RandomPick::MembersSongs => (ViewLead::MembersSongs, LIVE_TRACK_WALK, ""),
        RandomPick::MembersSongsOfYears => (
            ViewLead::MembersSongs,
            LIVE_TRACK_WALK,
            " AND t.year BETWEEN ? AND ?",
        ),
        RandomPick::PlayerMembersSongs => {
            (ViewLead::MembersSongs, "t.availability = 'indexed'", "")
        }
        RandomPick::Removed => (ViewLead::Removed, LIVE_TRACK_WALK, ""),
        RandomPick::RemovedOfYears => (
            ViewLead::Removed,
            LIVE_TRACK_WALK,
            " AND t.year BETWEEN ? AND ?",
        ),
    };
    let (from, clause) = lead.tracks();
    format!("SELECT t.id FROM {from} WHERE {live}{clause}{years} ORDER BY random() LIMIT ?")
}

/// Random tracks from a year span (`t.year BETWEEN ? AND ?`) filtered by `rule`.
/// When `sampled` is true, over-fetches `LIMIT ?` from the year index before
/// filtering (for high-share views) and returns `LIMIT ?`.
pub fn view_random_year_tracks(sampled: bool, rule: ViewWalkRule) -> String {
    if sampled {
        return format!(
            "SELECT p.id FROM ( \
                 SELECT t.id, t.local_album_id \
                 FROM local_tracks t INDEXED BY idx_local_tracks_year_id \
                 WHERE {LIVE_TRACK_WALK} AND t.year BETWEEN ? AND ? \
                 ORDER BY random() LIMIT ? \
             ) p WHERE 1=1{} LIMIT ?",
            rule.on_track("p"),
        );
    }
    format!(
        "SELECT t.id FROM local_tracks t INDEXED BY idx_local_tracks_year_id \
         WHERE {LIVE_TRACK_WALK}{} AND t.year BETWEEN ? AND ? ORDER BY random() LIMIT ?",
        rule.on_track("t"),
    )
}
