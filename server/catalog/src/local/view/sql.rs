//! The statements of one person's library lists, and the two slots the
//! shared list families take to read them.
//!
//! What a person sees is one rule, in `droppedneedle_library::holdings`.
//! A statement applies it through [`ViewRule::on`], which writes it on an
//! album id column, or through [`ViewLead`], which also says which rows
//! the statement starts from. `Everything` writes nothing, so a list over
//! the whole server is the text it would be with no slot at all.
//!
//! The rule's values are named binds (`:view_user`, `:view_whole`,
//! `:view_open`), so a slot moves no other bind; [`super::Seen`] binds
//! them by name and the rest in order.

#![allow(unused_parens)]

use droppedneedle_library::{
    in_nobodys_library, member_rows, view_own_in_album, view_own_sees_album, view_sees_album,
    view_sees_row, view_whole_not_in_album, view_whole_sees_album,
};

use crate::local::rules::artists::sql::WebArtistScope;
use crate::local::sql::{
    ALBUM_FORMAT_COUNTS, ALBUM_RELEASE_KEY, ALBUM_RELEASE_YEAR, APPEARANCE_FILTER, DECADES,
    FAVORITE_ALBUMS, FAVORITE_ARTISTS, FAVORITE_TRACKS, GENRES, LIVE_TRACK, LIVE_TRACK_WALK,
    OrderKey, TRACK_COLUMNS, TRACK_LOOKUPS, after, album_keys, favorite_artist_keys, key_columns,
    musicbrainz, order_by, owned_album, track_codec, track_keys,
};
use crate::local::stores::{AlbumSort, ArtistSort, TrackSort};

droppedneedle_kernel::sql_choice! {
    /// Which albums a statement keeps.
    pub(crate) enum ViewRule {
        /// Every album the server holds: the statement without the rule.
        Everything,
        /// The ones the person's library shows.
        Mine,
        /// The ones it does not show.
        NotMine,
        /// The ones no account's library shows.
        Nobody,
    }
}

impl ViewRule {
    /// The rule on the album id column `album_id`, as ` AND ...`.
    pub(crate) fn on(self, album_id: &str) -> String {
        match self {
            Self::Everything => String::new(),
            Self::Mine => format!(" AND {}", SEES.replace("@.id", album_id)),
            Self::NotMine => format!(" AND NOT ({})", SEES.replace("@.id", album_id)),
            Self::Nobody => format!(
                " AND {}",
                in_nobodys_library!("@").replace("@.id", album_id)
            ),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Which rows a list starts from, and which albums it keeps.
    pub(crate) enum ViewLead {
        /// Every row, as a list with no view.
        Everything,
        /// The list's own order, keeping what the person sees.
        Walk,
        /// The person's own albums.
        Members,
        /// The list's own order, keeping what the person does not see.
        Rest,
        /// Every album the person does not see.
        RestAlbums,
        /// The albums a whole-library person removed.
        Removed,
        /// Every album no account's library shows.
        Nobody,
    }
}

impl ViewLead {
    /// The albums this lead keeps, as a rule.
    pub(crate) fn rule(self) -> ViewRule {
        match self {
            Self::Everything => ViewRule::Everything,
            Self::Walk | Self::Members => ViewRule::Mine,
            Self::Rest | Self::RestAlbums | Self::Removed => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
        }
    }

    /// The albums `a` a list reads: its `FROM`, and what it adds to the
    /// end of the `WHERE`. The caller keeps its own owned-album test.
    pub(crate) fn albums(self) -> (&'static str, String) {
        match self {
            Self::Everything | Self::Walk | Self::Rest | Self::Nobody => {
                ("local_albums a", self.rule().on("a.id"))
            }
            Self::RestAlbums => (REST_ALBUMS, self.rule().on("a.id")),
            Self::Members => (
                PERSONS_ALBUMS,
                concat!(" AND ", member_rows!("mine")).to_owned(),
            ),
            Self::Removed => (PERSONS_ALBUMS, REMOVED_ROWS.to_owned()),
        }
    }

    /// The tracks `t` a list reads, as [`ViewLead::albums`]. The caller
    /// keeps its own live-track test.
    pub(crate) fn tracks(self) -> (&'static str, String) {
        match self {
            Self::Everything | Self::Walk | Self::Rest => {
                ("local_tracks t", self.rule().on("t.local_album_id"))
            }
            Self::RestAlbums => (
                REST_ALBUMS_TRACKS,
                format!(" AND {}{}", owned_album!("va"), self.rule().on("va.id")),
            ),
            Self::Nobody => (
                ALBUMS_TRACKS,
                format!(" AND {}{}", owned_album!("va"), self.rule().on("va.id")),
            ),
            Self::Members => (
                PERSONS_TRACKS,
                concat!(" AND ", member_rows!("mine")).to_owned(),
            ),
            Self::Removed => (PERSONS_TRACKS, REMOVED_ROWS.to_owned()),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// The albums a total is counted over: a lead that reads every row it
    /// counts, never a walk that stops at a page.
    pub(crate) enum ViewTally {
        /// Every album: the total with no view.
        Everything,
        /// The person's own albums.
        Members,
        /// Every album the person does not see.
        RestAlbums,
        /// The albums a whole-library person removed.
        Removed,
        /// Every album no account's library shows.
        Nobody,
    }
}

impl ViewTally {
    /// The lead that reads these albums.
    pub(crate) fn lead(self) -> ViewLead {
        match self {
            Self::Everything => ViewLead::Everything,
            Self::Members => ViewLead::Members,
            Self::RestAlbums => ViewLead::RestAlbums,
            Self::Removed => ViewLead::Removed,
            Self::Nobody => ViewLead::Nobody,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Narrowed leads that read lean pages through an index (never a full
    /// table scan), splitting `Walk` by library mode and set size so SQLite
    /// uses direct `EXISTS`/`NOT EXISTS` or a Bloom-filtered `IN`/`NOT IN`.
    pub(crate) enum ViewPageLead {
        /// Walk the sort index for an own library (`EXISTS`).
        WalkOwn,
        /// Walk the sort index for a small/medium own library (`IN` Bloom filter).
        WalkOwnIn,
        /// Walk the sort index for a whole library (`NOT EXISTS`).
        WalkWhole,
        /// Walk the sort index for a whole library with few removals (`NOT IN` Bloom filter).
        WalkWholeNotIn,
        /// Start from the person's own albums.
        Members,
        /// Walk the sort index, keeping what the person does not see.
        Rest,
        /// Start from a whole library's removed albums.
        Removed,
    }
}

impl ViewPageLead {
    fn is_walk(self) -> bool {
        matches!(
            self,
            Self::WalkOwn | Self::WalkOwnIn | Self::WalkWhole | Self::WalkWholeNotIn | Self::Rest
        )
    }

    fn albums(self) -> (&'static str, String) {
        match self {
            Self::WalkOwn => (
                "local_albums a",
                concat!(" AND ", view_own_sees_album!("a", "id")).to_owned(),
            ),
            Self::WalkOwnIn => (
                "local_albums a",
                concat!(" AND ", view_own_in_album!("a", "id")).to_owned(),
            ),
            Self::WalkWhole => (
                "local_albums a",
                concat!(" AND ", view_whole_sees_album!("a", "id")).to_owned(),
            ),
            Self::WalkWholeNotIn => (
                "local_albums a",
                concat!(" AND ", view_whole_not_in_album!("a", "id")).to_owned(),
            ),
            Self::Members => ViewLead::Members.albums(),
            Self::Rest => ViewLead::Rest.albums(),
            Self::Removed => ViewLead::Removed.albums(),
        }
    }

    fn tracks(self) -> (&'static str, String) {
        match self {
            Self::WalkOwn => (
                "local_tracks t",
                concat!(" AND ", view_own_sees_album!("t", "local_album_id")).to_owned(),
            ),
            Self::WalkOwnIn => (
                "local_tracks t",
                concat!(" AND ", view_own_in_album!("t", "local_album_id")).to_owned(),
            ),
            Self::WalkWhole => (
                "local_tracks t",
                concat!(" AND ", view_whole_sees_album!("t", "local_album_id")).to_owned(),
            ),
            Self::WalkWholeNotIn => (
                "local_tracks t",
                concat!(" AND ", view_whole_not_in_album!("t", "local_album_id")).to_owned(),
            ),
            Self::Members => ViewLead::Members.tracks(),
            Self::Rest => ViewLead::Rest.tracks(),
            Self::Removed => ViewLead::Removed.tracks(),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Library mode for over-fetched artist-sort album pages.
    pub(crate) enum ViewWalkMode {
        /// Own library (`EXISTS`).
        WalkOwn,
        /// Whole library (`NOT EXISTS`).
        WalkWhole,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album-driven leads that can serve a track offset page in one sort pass.
    pub(crate) enum ViewOffsetLead {
        /// The person's own albums.
        Members,
        /// The albums a whole-library person removed.
        Removed,
    }
}

impl ViewOffsetLead {
    pub(crate) fn from_lead(lead: ViewLead) -> Option<Self> {
        match lead {
            ViewLead::Members => Some(Self::Members),
            ViewLead::Removed => Some(Self::Removed),
            _ => None,
        }
    }

    fn lead(self) -> ViewLead {
        match self {
            Self::Members => ViewLead::Members,
            Self::Removed => ViewLead::Removed,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Left-out album leads for counting emptied artists in [`LocalCatalog::stats`].
    pub(crate) enum ViewEmptiedLead {
        /// The albums a whole-library person removed.
        Removed,
        /// Every album an own library does not see.
        RestAlbums,
    }
}

impl ViewEmptiedLead {
    fn lead(self) -> ViewLead {
        match self {
            Self::Removed => ViewLead::Removed,
            Self::RestAlbums => ViewLead::RestAlbums,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Direction and cursor state for lean unfiltered narrowed pages.
    pub(crate) struct ViewPageShape {
        pub(crate) descending: bool,
        pub(crate) after_cursor: bool,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album sorts backed by a sort index for lean unfiltered narrowed pages.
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
    /// Track sorts backed by a sort index for lean unfiltered narrowed pages.
    pub(crate) enum ViewTrackSort {
        Title,
        DateAdded,
        Album,
        Artist,
    }
}

impl ViewTrackSort {
    pub(crate) fn from_sort(sort: TrackSort) -> Option<Self> {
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
    /// Narrowed album rules for single-genre seeded track pages.
    pub(crate) enum ViewNarrowRule {
        /// The albums the person's library shows.
        Mine,
        /// The albums it does not show.
        NotMine,
        /// The albums no account's library shows.
        Nobody,
    }
}

impl ViewNarrowRule {
    pub(crate) fn from_rule(rule: ViewRule) -> Option<Self> {
        match rule {
            ViewRule::Mine => Some(Self::Mine),
            ViewRule::NotMine => Some(Self::NotMine),
            ViewRule::Nobody => Some(Self::Nobody),
            ViewRule::Everything => None,
        }
    }

    fn rule(self) -> ViewRule {
        match self {
            Self::Mine => ViewRule::Mine,
            Self::NotMine => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Narrowed leads that count unfiltered tracks via `local_albums.indexed_track_count`.
    pub(crate) enum ViewCountLead {
        /// The person's own albums.
        Members,
        /// Every album the person does not see.
        RestAlbums,
        /// The albums a whole-library person removed.
        Removed,
    }
}

impl ViewCountLead {
    pub(crate) fn from_lead(lead: ViewLead) -> Option<Self> {
        match lead {
            ViewLead::Members => Some(Self::Members),
            ViewLead::RestAlbums => Some(Self::RestAlbums),
            ViewLead::Removed => Some(Self::Removed),
            _ => None,
        }
    }

    fn lead(self) -> ViewLead {
        match self {
            Self::Members => ViewLead::Members,
            Self::RestAlbums => ViewLead::RestAlbums,
            Self::Removed => ViewLead::Removed,
        }
    }
}

/// Wrap a track key-page subquery (`SELECT k0, ..., k{last} ... LIMIT ?`) so
/// the outer query joins [`TRACK_LOOKUPS`] and reads [`TRACK_COLUMNS`] only
/// for the `LIMIT` winners, preserving the exact key columns at the end.
pub(crate) fn hydrate_track_page(keys: &[OrderKey], inner: &str) -> String {
    let last = keys.len() - 1;
    let outer_keys = (0..keys.len())
        .map(|i| format!("p.k{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let outer_order = keys
        .iter()
        .enumerate()
        .map(|(i, (_, desc))| format!("p.k{i} {}", if *desc { "DESC" } else { "ASC" }))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT {TRACK_COLUMNS}, {outer_keys} FROM ({inner}) p \
         CROSS JOIN local_tracks t ON t.id = p.k{last} {TRACK_LOOKUPS} \
         ORDER BY {outer_order}"
    )
}

droppedneedle_kernel::sql_choice! {
    /// How suggestions pick tracks at random from a person's view.
    pub(crate) enum RandomPick {
        /// Any track of the person's own albums.
        Members,
        /// A track of theirs from some years.
        MembersOfYears,
        /// A track from some years, in the view (full decade scan).
        Years,
        /// Over-fetch from some years then keep what the view shows (high share).
        YearsSampled,
    }
}

droppedneedle_kernel::sql_choice! {
    /// The artists an artist list reads and the two counts it sorts and
    /// scopes by. Everyone's are the kept `library_artist_counts`. One
    /// view's are counted from its albums, or, where the other albums are
    /// fewer, are the kept counts less what those hold.
    pub(crate) enum ArtistTally {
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
    }
}

impl ArtistTally {
    /// The artists a view counts from the albums of `tally`, or with `less`
    /// from all the others.
    pub(crate) fn of(tally: ViewTally, less: bool) -> Self {
        match (tally, less) {
            (ViewTally::Members, false) => Self::Members,
            (ViewTally::Members, true) => Self::LessMembers,
            (ViewTally::RestAlbums, false) => Self::RestAlbums,
            (ViewTally::RestAlbums, true) => Self::LessRestAlbums,
            (ViewTally::Removed, false) => Self::Removed,
            (ViewTally::Removed, true) => Self::LessRemoved,
            (ViewTally::Nobody, _) => Self::Nobody,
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
        }
    }

    /// The albums this view's artists are credited on, as a rule.
    pub(crate) fn rule(self) -> ViewRule {
        match self {
            Self::Everything => ViewRule::Everything,
            Self::Members | Self::LessRestAlbums | Self::LessRemoved => ViewRule::Mine,
            Self::RestAlbums | Self::Removed | Self::LessMembers => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
        }
    }

    /// The table of artists as `s`, with the columns of
    /// `library_artist_counts` a list reads.
    pub(crate) fn table(self) -> &'static str {
        match self {
            Self::Everything => "library_artist_counts s",
            _ => "view_artists s",
        }
    }

    /// The common table expressions [`ArtistTally::table`] needs, after a
    /// statement's own. An artist leads an album as its first album artist
    /// or any other one, once; an appearance is the kept credit pair's.
    pub(crate) fn with(self) -> String {
        let Some((lead, less)) = self.counted() else {
            return String::new();
        };
        let (from, clause) = lead.albums();
        let counted = format!(
            ", view_albums(id, leader) AS MATERIALIZED ( \
                SELECT a.id, a.album_artist_id FROM {from} WHERE {}{clause} \
            ), view_counts(artist_id, album_count, appearance_count) AS MATERIALIZED ( \
                SELECT artist_id, SUM(led), SUM(appears) FROM ( \
                    SELECT va.leader AS artist_id, 1 AS led, 0 AS appears FROM view_albums va \
                    UNION ALL \
                    SELECT laa.local_artist_id, 1, 0 FROM view_albums va \
                    CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
                    WHERE laa.local_artist_id != va.leader \
                    AND NOT EXISTS (SELECT 1 FROM local_album_artists lae \
                        WHERE lae.local_album_id = laa.local_album_id \
                        AND lae.local_artist_id = laa.local_artist_id \
                        AND lae.position < laa.position) \
                    UNION ALL \
                    SELECT p.local_artist_id, 0, 1 FROM view_albums va \
                    CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
                    WHERE +p.appearance = 1 \
                ) GROUP BY artist_id \
            ), view_artists(local_artist_id, folded_name, album_count, appearance_count) AS ",
            owned_album!("a"),
        );
        if less {
            // Every kept row leads an album or appears on one, so an
            // artist with neither left is not in this view.
            format!(
                "{counted}( \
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
                "{counted}( \
                    SELECT v.artist_id, r.folded_name, v.album_count, v.appearance_count \
                    FROM view_counts v CROSS JOIN local_artists r ON r.id = v.artist_id \
                    WHERE r.retired_into_artist_id IS NULL \
                ) "
            )
        }
    }
}

/// Whether artist `r` leads an album the rule keeps.
pub(crate) fn leads(rule: ViewRule) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = r.id AND {}{}) \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         JOIN local_albums lb ON lb.id = laa.local_album_id \
         WHERE laa.local_artist_id = r.id AND lb.album_artist_id != r.id AND {}{}))",
        owned_album!("la"),
        rule.on("la.id"),
        owned_album!("lb"),
        rule.on("lb.id"),
    )
}

/// Whether artist `r` appears, without leading, on an album the rule keeps.
pub(crate) fn appears(rule: ViewRule) -> String {
    format!(
        "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
         WHERE pa.local_artist_id = r.id AND pa.appearance = 1{})",
        rule.on("pa.local_album_id"),
    )
}

droppedneedle_kernel::sql! {
    /// The rule over a column of table `@`, written once over literals:
    /// [`ViewRule::on`] puts the column in its place.
    fragment SEES = (view_sees_album!("@", "id"));
    /// A person's rows as the albums a list starts from.
    fragment PERSONS_ALBUMS =
        "library_user_albums mine CROSS JOIN local_albums a ON a.id = mine.local_album_id";
    /// A person's rows as the tracks a list starts from.
    fragment PERSONS_TRACKS = "library_user_albums mine \
        CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
        ON t.local_album_id = mine.local_album_id";
    /// The tracks of albums read first, as `va`.
    fragment ALBUMS_TRACKS = "local_albums va \
        CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
        ON t.local_album_id = va.id";
    /// Albums outside an own library, found by merge-subtracting the covering
    /// album PK index against the person's PK-ordered holdings before any heap
    /// fetch (`:view_whole = 0` keeps the right arm empty for whole binds).
    fragment REST_ALBUMS = (concat!(
        "(SELECT a0.id FROM local_albums a0 INDEXED BY sqlite_autoindex_local_albums_1 \
         EXCEPT SELECT vm.local_album_id FROM library_user_albums vm \
         WHERE :view_whole = 0 AND ",
        member_rows!("vm"),
        ") rest CROSS JOIN local_albums a ON a.id = rest.id"
    ));
    /// Tracks of albums outside an own library, found by merge-subtracting the
    /// covering album PK index against the person's PK-ordered holdings before
    /// any heap fetch (`:view_whole = 0` keeps the right arm empty for whole
    /// binds).
    fragment REST_ALBUMS_TRACKS = (concat!(
        "(SELECT a0.id FROM local_albums a0 INDEXED BY sqlite_autoindex_local_albums_1 \
         EXCEPT SELECT vm.local_album_id FROM library_user_albums vm \
         WHERE :view_whole = 0 AND ",
        member_rows!("vm"),
        ") rest CROSS JOIN local_albums va ON va.id = rest.id \
         CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
         ON t.local_album_id = va.id"
    ));
    /// The rows of a whole library's removed albums.
    fragment REMOVED_ROWS = " AND mine.user_id = :view_user AND mine.state = 'removed'";
    /// Whether an album can be in nobody's library at all: none is while a
    /// whole-library account has removed nothing.
    pub(super) ANY_IN_NOBODYS = "SELECT NOT EXISTS (SELECT 1 FROM auth_users u \
         WHERE u.library_mode = 'whole' AND NOT EXISTS (SELECT 1 FROM library_user_albums m \
         WHERE m.user_id = u.id AND m.state = 'removed'))";
    /// Where each of a JSON list of albums (`?`) stands for the person:
    /// whether their library shows it, and whether they asked for it.
    pub(super) ALBUM_PLACES = (concat!(
        "SELECT q.value AS album_id, ",
        view_sees_row!("vm"),
        " AS seen, COALESCE(vm.state = 'asked', 0) AS asked \
         FROM json_each(?) q \
         LEFT JOIN library_user_albums vm \
         ON vm.user_id = :view_user AND vm.local_album_id = q.value"
    ));
    pub(super) row AlbumPlaceRow for [ALBUM_PLACES] {
        album_id: String,
        seen: bool,
        asked: bool,
    }
    /// Lean unfiltered narrowed album page: keys only, no smart CTEs or filter binds.
    family VIEW_ALBUM_PAGE = view_album_page;
    /// Lean unfiltered narrowed album page in Artist order, over-fetching top rows
    /// before checking the view so high-share views avoid 10k probes.
    family VIEW_ALBUM_ARTIST_PAGE = view_album_artist_page;
    /// Lean format-filtered narrowed album page in Name order.
    family VIEW_ALBUM_FORMAT_PAGE = view_album_format_page;
    /// Lean unfiltered narrowed album count.
    family VIEW_ALBUM_COUNT = view_album_count;
    /// Artists emptied by a view's left-out albums, for fast stats_cold counts.
    family VIEW_EMPTIED_ARTIST_COUNT = view_emptied_artist_count;
    /// Lean unfiltered narrowed track page: single-query subquery hydration.
    family VIEW_TRACK_PAGE = view_track_page;
    /// Lean unfiltered narrowed track offset key lookup (no smart CTEs).
    family VIEW_TRACK_KEY_AT = view_track_key_at;
    /// Single-pass offset track page for album-driven `Members|Removed` leads.
    family VIEW_TRACK_OFFSET_PAGE = view_track_offset_page;
    /// Lean single-genre seeded narrowed track page: single-query subquery hydration.
    family VIEW_GENRE_SEEDED_TRACK_PAGE = view_genre_seeded_track_page;
    /// Lean single-genre catalog-walk narrowed track page: single-query subquery hydration.
    family VIEW_GENRE_TRACK_WALK = view_genre_track_walk;
    /// Lean unfiltered narrowed track count summing `local_albums.indexed_track_count`.
    family VIEW_TRACK_COUNT = view_track_count;
    /// Lean unfiltered narrowed artist page in name order: skips smart CTEs and filter binds.
    family VIEW_ARTIST_BY_NAME_PAGE = view_artist_by_name_page;
    /// Albums per primary format, most first.
    family VIEW_ALBUM_FORMATS = view_album_formats;
    /// Genres by track count, name tiebreak.
    family VIEW_GENRES = view_genres;
    /// Streamable tracks and their bytes per file format.
    family VIEW_TRACK_FORMATS = view_track_formats;
    /// Owned albums per decade, oldest first.
    family VIEW_DECADES = view_decades;
    /// The newest album of a decade with art of its own, or with a
    /// release group to ask for one.
    family VIEW_DECADE_COVER = view_decade_cover;
    /// The newest albums of an own library, by when each joined it.
    pub(crate) OWN_RECENT_ALBUM_IDS = (concat!(
        "SELECT a.id FROM library_user_albums mine INDEXED BY idx_library_user_albums_changed \
         CROSS JOIN local_albums a ON a.id = mine.local_album_id WHERE ",
        member_rows!("mine"), " AND ", owned_album!("a"),
        " ORDER BY mine.changed_at DESC, mine.local_album_id DESC LIMIT ?"
    ));
    /// The newest albums a whole library shows, walking the creation index.
    pub(crate) VIEW_RECENT_ALBUM_IDS = (concat!(
        "SELECT a.id FROM local_albums a WHERE ", owned_album!("a"), " AND ",
        view_sees_album!("a", "id"), " ORDER BY a.created_at DESC, a.id DESC LIMIT ?"
    ));
    /// The person's (bound three times) favourites per kind, counted as
    /// their Favourites lists count them: listed albums, streamable tracks
    /// and listed artists, each the rule keeps.
    family VIEW_FAVORITE_COUNTS = view_favorite_counts;
    /// Streamable tracks picked at random, of any year or of some.
    family VIEW_RANDOM_TRACKS = view_random_tracks;
    /// How many listed albums an artist leads: that page's binds, -1 last.
    family VIEW_LED_ALBUM_COUNT = view_led_album_count;
    /// How many albums an artist appears on: that page's binds, -1 last.
    family VIEW_APPEARANCE_COUNT = view_appearance_count;
}

/// Lean unfiltered narrowed album page: pins the sort index on walk leads
/// so SQLite keeps the early-exit index walk with or without planner stats.
pub(crate) fn view_album_page(
    sort: ViewAlbumSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
) -> String {
    let keys = album_keys(sort.sort(), shape.descending);
    let (base_from, view) = lead.albums();
    let from = if lead.is_walk() {
        match sort {
            ViewAlbumSort::Name => "local_albums a INDEXED BY idx_local_albums_ownership",
            ViewAlbumSort::DateAdded => "local_albums a INDEXED BY idx_local_albums_created",
            ViewAlbumSort::Year if shape.descending => {
                "local_albums a INDEXED BY idx_local_albums_release_sort_newest"
            }
            ViewAlbumSort::Year => "local_albums a INDEXED BY idx_local_albums_release_sort_oldest",
        }
    } else {
        base_from
    };
    format!(
        "SELECT {} FROM {from} WHERE {}{view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean unfiltered narrowed album page in Artist order for high-share views:
/// finds the top `LIMIT ?` albums without view probes, then filters only those
/// winners by the view and returns `LIMIT ?`.
pub(crate) fn view_album_artist_page(shape: ViewPageShape, mode: ViewWalkMode) -> String {
    let keys = album_keys(AlbumSort::Artist, shape.descending);
    let dir = if shape.descending { "DESC" } else { "ASC" };
    let pred = match mode {
        ViewWalkMode::WalkOwn => view_own_sees_album!("p", "k2"),
        ViewWalkMode::WalkWhole => view_whole_sees_album!("p", "k2"),
    };
    format!(
        "SELECT p.k0, p.k1, p.k2 FROM ( \
             SELECT COALESCE(a.album_artist_name_folded, '') AS k0, a.title_folded AS k1, \
             a.id AS k2 FROM local_albums a WHERE {}{} ORDER BY {} LIMIT ? \
         ) p WHERE {pred} ORDER BY p.k0 {dir}, p.k1 {dir}, p.k2 {dir} LIMIT ?",
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean format-filtered narrowed album page in Name order (`without = false`
/// keeps formats in the JSON list; `without = true` excludes them).
pub(crate) fn view_album_format_page(
    shape: ViewPageShape,
    lead: ViewPageLead,
    without: bool,
) -> String {
    let keys = album_keys(AlbumSort::Name, shape.descending);
    let (base_from, view) = lead.albums();
    let from = if lead.is_walk() {
        "local_albums a INDEXED BY idx_local_albums_ownership"
    } else {
        base_from
    };
    let fmt = if without {
        " AND instr(?, ',' || LOWER(COALESCE(a.primary_format, '')) || ',') = 0"
    } else {
        " AND instr(?, ',' || LOWER(COALESCE(a.primary_format, '')) || ',') > 0"
    };
    format!(
        "SELECT {} FROM {from} WHERE {}{fmt}{view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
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

/// Count of artists in `library_artist_counts` whose albums and appearances
/// are completely covered by `lead`'s left-out albums.
pub(crate) fn view_emptied_artist_count(lead: ViewEmptiedLead) -> String {
    let (from, clause) = lead.lead().albums();
    format!(
        "WITH view_albums(id, leader) AS MATERIALIZED ( \
             SELECT a.id, a.album_artist_id FROM {from} WHERE {}{clause} \
         ), view_counts(artist_id, album_count, appearance_count) AS ( \
             SELECT artist_id, SUM(led), SUM(appears) FROM ( \
                 SELECT va.leader AS artist_id, 1 AS led, 0 AS appears FROM view_albums va \
                 UNION ALL \
                 SELECT laa.local_artist_id, 1, 0 FROM view_albums va \
                 CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
                 WHERE laa.local_artist_id != va.leader \
                 AND NOT EXISTS (SELECT 1 FROM local_album_artists lae \
                     WHERE lae.local_album_id = laa.local_album_id \
                     AND lae.local_artist_id = laa.local_artist_id \
                     AND lae.position < laa.position) \
                 UNION ALL \
                 SELECT p.local_artist_id, 0, 1 FROM view_albums va \
                 CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
                 WHERE +p.appearance = 1 \
             ) GROUP BY artist_id \
         ) \
         SELECT COUNT(*) AS total FROM view_counts v \
         CROSS JOIN library_artist_counts c ON c.local_artist_id = v.artist_id \
         WHERE c.album_count <= v.album_count AND c.appearance_count <= v.appearance_count",
        owned_album!("a"),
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

/// Lean unfiltered narrowed track page: finds the page's keys first, then
/// joins [`TRACK_LOOKUPS`] only for the `LIMIT` winners in one statement.
pub(crate) fn view_track_page(
    sort: ViewTrackSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let (_, view) = lead.tracks();
    let from = track_walk_from(sort, lead);
    let inner = format!(
        "SELECT {} FROM {from} WHERE {LIVE_TRACK_WALK}{view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean unfiltered narrowed track key-at-offset lookup (no smart CTEs).
pub(crate) fn view_track_key_at(
    sort: ViewTrackSort,
    descending: bool,
    lead: ViewPageLead,
) -> String {
    let keys = track_keys(sort.sort(), descending);
    let (_, view) = lead.tracks();
    let from = track_walk_from(sort, lead);
    format!(
        "SELECT {} FROM {from} WHERE {LIVE_TRACK_WALK}{view} ORDER BY {} LIMIT ? OFFSET ?",
        key_columns(&keys),
        order_by(&keys),
    )
}

/// Single-pass offset track page for `Members` or `Removed`: sorts the
/// person's tracks once with `LIMIT ? OFFSET ?` and hydrates only the page.
pub(crate) fn view_track_offset_page(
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

/// Lean single-genre seeded narrowed track page: drives straight from
/// `local_track_genres` without the 7-way smart seed UNION, residual CTE, or
/// redundant genre re-check, then hydrates only the `LIMIT` winners.
pub(crate) fn view_genre_seeded_track_page(
    sort: ViewTrackSort,
    shape: ViewPageShape,
    rule: ViewNarrowRule,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let inner = format!(
        "SELECT {} FROM local_track_genres g INDEXED BY idx_local_track_genres_folded \
         CROSS JOIN local_tracks t ON t.id = g.local_track_id \
         WHERE g.folded_name = ? AND +{LIVE_TRACK_WALK}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        rule.rule().on("t.local_album_id"),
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
pub(crate) fn view_genre_track_walk(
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
pub(crate) fn view_track_count(lead: ViewCountLead) -> String {
    let (from, view) = lead.lead().albums();
    format!(
        "SELECT COALESCE(SUM(a.indexed_track_count), 0) FROM {from} WHERE {}{view}",
        owned_album!("a"),
    )
}

/// Lean unfiltered narrowed artist page in name order: walks
/// `idx_local_artists_folded` without smart CTEs, residual rules, or unused
/// filter binds.
pub(crate) fn view_artist_by_name_page(
    scope: WebArtistScope,
    shape: ViewPageShape,
    rule: ViewNarrowRule,
) -> String {
    let keys = favorite_artist_keys(ArtistSort::Name, shape.descending);
    let rule = rule.rule();
    let in_view = match scope {
        WebArtistScope::AlbumArtists => leads(rule),
        WebArtistScope::Contributors => appears(rule),
        WebArtistScope::All => format!("({} OR {})", leads(rule), appears(rule)),
    };
    format!(
        "SELECT {} FROM local_artists r INDEXED BY idx_local_artists_folded \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id \
         WHERE {in_view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Albums per primary format, as `ALBUM_FORMAT_COUNTS`.
pub(crate) fn view_album_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return ALBUM_FORMAT_COUNTS.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    format!(
        "SELECT a.primary_format AS format, COUNT(*) AS albums FROM {from} \
         WHERE {} AND a.primary_format IS NOT NULL{clause} GROUP BY 1 ORDER BY 2 DESC, 1",
        owned_album!("a"),
    )
}

/// Genres with their tracks and albums, as `GENRES`.
pub(crate) fn view_genres(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return GENRES.text().to_owned();
    }
    let (from, clause) = tally.lead().tracks();
    // `RestAlbums` and `Nobody` already filter `va` through `owned_album!`,
    // which excludes retired albums, so `t.availability = 'indexed'` suffices.
    let live = match tally {
        ViewTally::RestAlbums | ViewTally::Nobody => "t.availability = 'indexed'",
        ViewTally::Everything | ViewTally::Members | ViewTally::Removed => LIVE_TRACK_WALK,
    };
    format!(
        "SELECT g.folded_name AS folded_name, MIN(g.name) AS name, COUNT(*) AS track_count, \
         COUNT(DISTINCT t.local_album_id) AS album_count \
         FROM {from} CROSS JOIN local_track_genres g ON g.local_track_id = t.id \
         WHERE {live}{clause} GROUP BY g.folded_name ORDER BY track_count DESC, name ASC"
    )
}

/// Streamable tracks and their bytes per format, under the names
/// `catalog_track_format_stats` keeps everyone's by.
pub(crate) fn view_track_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return "SELECT file_format AS format, indexed_tracks AS tracks, indexed_bytes AS bytes \
                FROM catalog_track_format_stats WHERE indexed_tracks > 0"
            .to_owned();
    }
    let (from, clause) = tally.lead().tracks();
    format!(
        "SELECT LOWER({}) AS format, COUNT(*) AS tracks, \
         COALESCE(SUM(t.file_size_bytes), 0) AS bytes \
         FROM {from} WHERE {LIVE_TRACK_WALK}{clause} GROUP BY 1",
        track_codec!("t"),
    )
}

/// Owned albums per decade, as `DECADES`.
pub(crate) fn view_decades(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return DECADES.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    format!(
        "SELECT ({ALBUM_RELEASE_YEAR} / 10 * 10) AS decade, COUNT(*) AS album_count FROM {from} \
         WHERE {} AND {ALBUM_RELEASE_KEY} > ''{clause} GROUP BY decade ORDER BY decade ASC",
        owned_album!("a"),
    )
}

/// The decade `[?, ?)`'s newest album with a folder image or an embedded
/// picture, or with `linked` one with a release group. On `Walk`, gates the
/// view check behind `EXISTS (art)` so albums without art never probe
/// `library_user_albums`.
pub(crate) fn view_decade_cover(lead: ViewLead, linked: bool) -> String {
    let art = if linked {
        concat!(
            "SELECT 1 FROM local_album_external_identities ae WHERE ae.local_album_id = a.id AND ",
            musicbrainz!("ae"),
            " AND trim(ae.release_group_mbid) != ''"
        )
    } else {
        "SELECT 1 FROM local_album_artwork w \
         WHERE w.local_album_id = a.id AND w.source IN ('folder', 'embedded')"
    };
    if lead == ViewLead::Walk {
        return format!(
            "SELECT a.id FROM local_albums a WHERE {} \
             AND {ALBUM_RELEASE_KEY} >= printf('%04d', ?) AND {ALBUM_RELEASE_KEY} < printf('%04d', ?) \
             AND CASE WHEN EXISTS ({art}) THEN {} ELSE 0 END \
             ORDER BY {ALBUM_RELEASE_KEY} DESC, a.created_at DESC, a.id DESC LIMIT 1",
            owned_album!("a"),
            view_sees_album!("a", "id"),
        );
    }
    let (from, clause) = lead.albums();
    format!(
        "SELECT a.id FROM {from} WHERE {} \
         AND {ALBUM_RELEASE_KEY} >= printf('%04d', ?) AND {ALBUM_RELEASE_KEY} < printf('%04d', ?) \
         AND EXISTS ({art}){clause} \
         ORDER BY {ALBUM_RELEASE_KEY} DESC, a.created_at DESC, a.id DESC LIMIT 1",
        owned_album!("a"),
    )
}

/// Tracks at random: of some years, from the first to the last (bound
/// first), then the limit (or over-fetch cap and limit for `YearsSampled`).
pub(crate) fn view_random_tracks(pick: RandomPick) -> String {
    if pick == RandomPick::YearsSampled {
        return format!(
            "SELECT p.id FROM ( \
                 SELECT t.id, t.local_album_id \
                 FROM local_tracks t INDEXED BY idx_local_tracks_year_id \
                 WHERE {LIVE_TRACK_WALK} AND t.year BETWEEN ? AND ? \
                 ORDER BY random() LIMIT ? \
             ) p WHERE {} LIMIT ?",
            view_sees_album!("p", "local_album_id"),
        );
    }
    let (from, clause) = match pick {
        RandomPick::Members | RandomPick::MembersOfYears => ViewLead::Members.tracks(),
        // The years' own index: the view keeps most of them.
        RandomPick::Years => (
            "local_tracks t INDEXED BY idx_local_tracks_year_id",
            ViewRule::Mine.on("t.local_album_id"),
        ),
        RandomPick::YearsSampled => unreachable!(),
    };
    let years = match pick {
        RandomPick::Members => "",
        RandomPick::MembersOfYears | RandomPick::Years => " AND t.year BETWEEN ? AND ?",
        RandomPick::YearsSampled => unreachable!(),
    };
    format!(
        "SELECT t.id FROM {from} WHERE {LIVE_TRACK_WALK}{clause}{years} ORDER BY random() LIMIT ?"
    )
}

/// [`VIEW_FAVORITE_COUNTS`] for the rule.
pub(crate) fn view_favorite_counts(rule: ViewRule) -> String {
    let artists = match rule {
        ViewRule::Everything => String::new(),
        _ => format!(" WHERE ({} OR {})", leads(rule), appears(rule)),
    };
    format!(
        "SELECT 'album' AS kind, COUNT(*) AS total FROM {FAVORITE_ALBUMS} WHERE {}{} \
         UNION ALL SELECT 'track', COUNT(*) FROM {FAVORITE_TRACKS} WHERE {LIVE_TRACK}{} \
         UNION ALL SELECT 'artist', COUNT(*) FROM {FAVORITE_ARTISTS} \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id{artists}",
        owned_album!("a"),
        rule.on("a.id"),
        rule.on("t.local_album_id"),
    )
}

/// How many albums [`led_album_page`] lists for the rule.
pub(crate) fn view_led_album_count(rule: ViewRule) -> String {
    format!(
        "SELECT COUNT(*) FROM ( \
         SELECT la.id AS id FROM local_albums la WHERE la.album_artist_id = ? \
         UNION \
         SELECT laa.local_album_id AS id FROM local_album_artists laa \
         WHERE laa.local_artist_id = ?) owned \
         JOIN local_albums a ON a.id = owned.id WHERE {}{}",
        owned_album!("a"),
        rule.on("a.id"),
    )
}

/// How many albums [`appearance_page`] lists for the rule.
pub(crate) fn view_appearance_count(rule: ViewRule) -> String {
    format!(
        "SELECT COUNT(*) FROM local_albums a WHERE {APPEARANCE_FILTER}{}",
        rule.on("a.id"),
    )
}
