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

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::{
    in_nobodys_library, member_rows, view_own_in_album, view_own_sees_album, view_sees_album,
    view_sees_row, view_whole_hides_album, view_whole_not_in_album, view_whole_sees_album,
};

use crate::local::rules::artists::sql::WebArtistScope;
use crate::local::sql::{
    ALBUM_FORMAT_COUNTS, ALBUM_RELEASE_KEY, ALBUM_RELEASE_YEAR, APPEARANCE_FILTER, DECADES,
    FAVORITE_ALBUMS, FAVORITE_ARTISTS, FAVORITE_TRACKS, GENRES, LIVE_TRACK, LIVE_TRACK_WALK,
    OrderKey, SHUFFLE_SEED, TRACK_COLUMNS, TRACK_LOOKUPS, TRACK_SCOPE, after, album_keys,
    artist_led_tracks_over, favorite_artist_keys, first_co_credit, key_columns, musicbrainz,
    order_by, owned_album, owned_album_indexed, rated_within, track_codec, track_keys, track_words,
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
    /// Mode-split view rule: `Everything` writes no predicate, `Walk*` splits
    /// `Mine` by library mode and set size so SQLite uses direct
    /// `EXISTS`/`NOT EXISTS` (`LIMIT 1`) or Bloom-filtered `IN`/`NOT IN`, and
    /// `NotMine`/`Nobody` keep the other views.
    pub(crate) enum ViewWalkRule {
        /// Every album on the server.
        Everything,
        /// Own library (`:view_whole = 0`), correlated PK probe (`LIMIT 1`).
        WalkOwn,
        /// Own library (`:view_whole = 0`), Bloom-filter `IN` for small/medium sets.
        WalkOwnIn,
        /// Whole library (`:view_whole = 1`), correlated PK probe (`LIMIT 1`).
        WalkWhole,
        /// Whole library (`:view_whole = 1`), Bloom-filter `NOT IN` for few removals.
        WalkWholeNotIn,
        /// Albums outside an own library (`:view_whole = 0`), correlated PK probe.
        NotMineOwn,
        /// Albums outside a whole library (`:view_whole = 1`), correlated PK probe.
        NotMineWhole,
        /// Albums outside the person's library (mode-agnostic fallback).
        NotMine,
        /// Albums in nobody's library.
        Nobody,
    }
}

impl ViewWalkRule {
    /// The predicate on `{table}.{column}`, as ` AND ...` (empty for `Everything`).
    pub(crate) fn on(self, table: &str, column: &str) -> String {
        let col = format!("{table}.{column}");
        match self {
            Self::Everything => String::new(),
            Self::WalkOwn => format!(
                " AND {}",
                view_own_sees_album!("@", "id").replace("@.id", &col)
            ),
            Self::WalkOwnIn => format!(
                " AND {}",
                view_own_in_album!("@", "id").replace("@.id", &col)
            ),
            Self::WalkWhole => format!(
                " AND {}",
                view_whole_sees_album!("@", "id").replace("@.id", &col)
            ),
            Self::WalkWholeNotIn => format!(
                " AND {}",
                view_whole_not_in_album!("@", "id").replace("@.id", &col)
            ),
            Self::NotMineOwn => format!(
                " AND NOT {}",
                view_own_sees_album!("@", "id").replace("@.id", &col)
            ),
            Self::NotMineWhole => format!(
                " AND {}",
                view_whole_hides_album!("@", "id").replace("@.id", &col)
            ),
            Self::NotMine => ViewRule::NotMine.on(&col),
            Self::Nobody => ViewRule::Nobody.on(&col),
        }
    }

    /// Whether artist `r` leads an album this rule keeps.
    pub(crate) fn leads(self) -> String {
        format!(
            "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = r.id AND {}{}) \
             OR EXISTS (SELECT 1 FROM local_album_artists laa \
             JOIN local_albums lb ON lb.id = laa.local_album_id \
             WHERE laa.local_artist_id = r.id AND lb.album_artist_id != r.id AND {}{}))",
            owned_album_indexed!("la"),
            self.on("la", "id"),
            owned_album!("lb"),
            self.on("lb", "id"),
        )
    }

    /// Whether artist `r` appears, without leading, on an album this rule keeps.
    pub(crate) fn appears(self) -> String {
        format!(
            "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
             WHERE pa.local_artist_id = r.id AND pa.appearance = 1{})",
            self.on("pa", "local_album_id"),
        )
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
        /// Walk the sort index for albums outside an own library (`NOT EXISTS`).
        RestOwn,
        /// Start from a whole library's removed albums.
        Removed,
    }
}

impl ViewPageLead {
    fn walk_rule(self) -> Option<ViewWalkRule> {
        match self {
            Self::WalkOwn => Some(ViewWalkRule::WalkOwn),
            Self::WalkOwnIn => Some(ViewWalkRule::WalkOwnIn),
            Self::WalkWhole => Some(ViewWalkRule::WalkWhole),
            Self::WalkWholeNotIn => Some(ViewWalkRule::WalkWholeNotIn),
            Self::RestOwn => Some(ViewWalkRule::NotMineOwn),
            Self::Members | Self::Removed => None,
        }
    }

    fn is_walk(self) -> bool {
        self.walk_rule().is_some()
    }

    fn albums(self) -> (&'static str, String) {
        if let Some(rule) = self.walk_rule() {
            return ("local_albums a", rule.on("a", "id"));
        }
        match self {
            Self::Members => ViewLead::Members.albums(),
            Self::Removed => ViewLead::Removed.albums(),
            _ => unreachable!(),
        }
    }

    fn tracks(self) -> (&'static str, String) {
        if let Some(rule) = self.walk_rule() {
            return ("local_tracks t", rule.on("t", "local_album_id"));
        }
        match self {
            Self::Members => ViewLead::Members.tracks(),
            Self::Removed => ViewLead::Removed.tracks(),
            _ => unreachable!(),
        }
    }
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
    /// Track sorts supported by lean favorite track pages.
    pub(crate) enum ViewFavTrackSort {
        Title,
        DateAdded,
        Album,
        Artist,
        Favorited,
    }
}

impl ViewFavTrackSort {
    pub(crate) fn from_sort(sort: TrackSort) -> Option<Self> {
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
    /// Artist sorts supported by lean favorite artist pages.
    pub(crate) enum ViewFavArtistSort {
        Name,
        DateAdded,
        Favorited,
    }
}

impl ViewFavArtistSort {
    pub(crate) fn from_sort(sort: ArtistSort) -> Option<Self> {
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
    /// Left-out album leads for single-pass stats delta counts.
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
    /// Direction and cursor state for lean narrowed pages.
    pub(crate) struct ViewPageShape {
        pub(crate) descending: bool,
        pub(crate) after_cursor: bool,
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
    /// Track sorts backed by a sort index for lean narrowed pages.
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
    /// Count-ordered artist sorts supporting top-K delta-adjusted walks.
    pub(crate) enum ViewArtistCountSort {
        AlbumCount,
        AppearanceCount,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Complement leads for top-K count-ordered artist pages (names match
    /// `ArtistTally` so the leak sentinel tests them as `Mine`).
    pub(crate) enum ViewArtistCountLead {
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
    /// Single-variant choice carrying `WalkWholeNotIn` so the leak sentinel
    /// enumerates single-statement few-removal offset pages as whole-library `Mine`.
    pub(crate) enum ViewFewRemoved {
        WalkWholeNotIn,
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
/// Projects `t.rowid` from the inner scan so hydration uses a single integer
/// primary-key seek instead of a text secondary-index lookup per row.
pub(crate) fn hydrate_track_page(keys: &[OrderKey], inner: &str) -> String {
    debug_assert!(inner.starts_with("SELECT "));
    let inner_with_rowid = inner.replacen("SELECT ", "SELECT t.rowid AS _rid, ", 1);
    let (outer_keys, outer_order) = outer_key_parts(keys);
    format!(
        "SELECT {TRACK_COLUMNS}, {outer_keys} FROM ({inner_with_rowid}) p \
         CROSS JOIN local_tracks t ON t.rowid = p._rid {TRACK_LOOKUPS} \
         ORDER BY {outer_order}"
    )
}

/// A key page `p`'s key columns `p.k0, ...` and its order over them, for a
/// query that reads the page's rows again outside it.
fn outer_key_parts(keys: &[OrderKey]) -> (String, String) {
    let columns = (0..keys.len())
        .map(|i| format!("p.k{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let order = keys
        .iter()
        .enumerate()
        .map(|(i, (_, desc))| format!("p.k{i} {}", if *desc { "DESC" } else { "ASC" }))
        .collect::<Vec<_>>()
        .join(", ");
    (columns, order)
}

droppedneedle_kernel::sql_choice! {
    /// Track sorts that carry a letter index (`Title`, `Artist`, or `Album`).
    pub(crate) enum ViewTrackLetterSort {
        Title,
        Artist,
        Album,
    }
}

impl ViewTrackLetterSort {
    pub(crate) fn from_sort(sort: TrackSort) -> Option<Self> {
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

droppedneedle_kernel::sql_choice! {
    /// How suggestions pick tracks at random from a person's view.
    pub(crate) enum RandomPick {
        /// Any track of the person's own albums.
        Members,
        /// A track of theirs from some years.
        MembersOfYears,
        /// Any track of a whole-library person's removed albums.
        Removed,
        /// A track of their removed albums from some years.
        RemovedOfYears,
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

    /// Whether this tally computes counts directly from `view_albums` (so
    /// `view_artists` carries `led_tracks` and `appear_tracks` inline).
    pub(crate) fn has_inline_tracks(self) -> bool {
        matches!(
            self,
            Self::Members | Self::RestAlbums | Self::Removed | Self::Nobody
        )
    }

    /// The common table expressions [`ArtistTally::table`] needs, after a
    /// statement's own. An artist leads an album as its first album artist
    /// or any other one, once; an appearance is the kept credit pair's.
    pub(crate) fn with(self) -> String {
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
pub(crate) enum ViewCountKind {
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
pub(crate) fn view_counts_cte(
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
    if kind == ViewCountKind::AppearancesOnly {
        // `library_artist_album_credits.appearance = 1` already guarantees the
        // album is live and owned (`trg_artist_album_credits_refresh`), so
        // `Removed` can join credits directly without fetching `local_albums`.
        if lead == ViewLead::Removed {
            return format!(
                "view_counts(artist_id, album_count, appearance_count) AS {mat}( \
                    SELECT p.local_artist_id, 0, COUNT(*) FROM library_user_albums mine \
                    CROSS JOIN library_artist_album_credits p ON p.local_album_id = mine.local_album_id \
                    WHERE mine.user_id = :view_user AND mine.state = 'removed' AND +p.appearance = 1 \
                    GROUP BY p.local_artist_id \
                )"
            );
        }
        return format!(
            "view_albums(id) AS MATERIALIZED ( \
                SELECT a.id FROM {from} WHERE {}{clause} \
            ), view_counts(artist_id, album_count, appearance_count) AS {mat}( \
                SELECT p.local_artist_id, 0, COUNT(*) FROM view_albums va \
                CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
                WHERE +p.appearance = 1 GROUP BY p.local_artist_id \
            )",
            owned_album!("a"),
        );
    }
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
                "a.id, a.album_artist_id, a.indexed_track_count",
                "artist_id, album_count, appearance_count, led_tracks, appear_tracks",
                "SUM(led), SUM(appears), SUM(led_t), SUM(app_t)",
                ", 1 AS led, 0 AS appears, va.tracks AS led_t, 0 AS app_t",
                ", 1, 0, va.tracks, 0",
                Some("p.local_artist_id, 0, 1, 0, p.indexed_tracks"),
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
                 WHERE +p.appearance = 1"
            )
        })
        .unwrap_or_default();
    format!(
        "view_albums({album_cols}) AS MATERIALIZED ( \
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

/// Whether artist `r` is in `scope` under `rule`.
fn artist_in_view_scope(scope: WebArtistScope, rule: ViewWalkRule) -> String {
    match scope {
        WebArtistScope::AlbumArtists => rule.leads(),
        WebArtistScope::Contributors => rule.appears(),
        WebArtistScope::All => format!("({} OR {})", rule.leads(), rule.appears()),
    }
}

/// Strictly-before tuple predicate against CTE columns `{cte}.k0, ...`, exact
/// mirror of `local::sql::after` for both single- and mixed-direction keys.
fn before_cte(keys: &[OrderKey], cte: &str) -> String {
    if keys.iter().all(|(_, desc)| *desc == keys[0].1) {
        let cols: Vec<&str> = keys.iter().map(|(expr, _)| *expr).collect();
        let rhs: Vec<String> = (0..keys.len()).map(|i| format!("{cte}.k{i}")).collect();
        let op = if keys[0].1 { ">" } else { "<" };
        return format!("({}) {op} ({})", cols.join(", "), rhs.join(", "));
    }
    fn spelled_before(keys: &[OrderKey], cte: &str, idx: usize) -> String {
        let (expr, desc) = keys[0];
        let op = if desc { ">" } else { "<" };
        if keys.len() == 1 {
            return format!("{expr} {op} {cte}.k{idx}");
        }
        format!(
            "({expr} {op} {cte}.k{idx} OR ({expr} = {cte}.k{idx} AND {}))",
            spelled_before(&keys[1..], cte, idx + 1)
        )
    }
    spelled_before(keys, cte, 0)
}

/// At-or-after tuple predicate against scalar subqueries over 1-row CTE `{cte}`
/// so `{cte}` stays out of the outer `FROM` clause and SQLite seeks the sort
/// index directly without a temp B-tree sort.
fn at_or_after_cte(keys: &[OrderKey], cte: &str) -> String {
    let (first, first_desc) = keys[0];
    let bound_op = if first_desc { "<=" } else { ">=" };
    if keys.iter().all(|(_, desc)| *desc == first_desc) {
        let cols: Vec<&str> = keys.iter().map(|(expr, _)| *expr).collect();
        let rhs: Vec<String> = (0..keys.len()).map(|i| format!("k{i}")).collect();
        return format!(
            " AND {first} {bound_op} (SELECT k0 FROM {cte}) AND ({}) {bound_op} (SELECT {} FROM {cte})",
            cols.join(", "),
            rhs.join(", "),
        );
    }
    fn spelled_before_scalar(keys: &[OrderKey], cte: &str, idx: usize) -> String {
        let (expr, desc) = keys[0];
        let op = if desc { ">" } else { "<" };
        if keys.len() == 1 {
            return format!("{expr} {op} (SELECT k{idx} FROM {cte})");
        }
        format!(
            "({expr} {op} (SELECT k{idx} FROM {cte}) OR ({expr} = (SELECT k{idx} FROM {cte}) AND {}))",
            spelled_before_scalar(&keys[1..], cte, idx + 1)
        )
    }
    format!(
        " AND {first} {bound_op} (SELECT k0 FROM {cte}) AND NOT ({})",
        spelled_before_scalar(keys, cte, 0)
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
    /// Narrowed plain-toolbar album filter matching `local::sql::ALBUM_FILTER`'s
    /// 30 binds, replacing the `local_tracks` min-tracks probe with O(1)
    /// `a.indexed_track_count > ?` maintained by migration 0232.
    fragment VIEW_ALBUM_FILTER = (owned_album!("a"))
        + " AND (? IS NULL OR a.title_folded LIKE ? ESCAPE '\\' \
         OR a.album_artist_name_folded LIKE ? ESCAPE '\\') \
         AND (? IS NULL OR a.album_artist_id = ? \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         WHERE laa.local_album_id = a.id AND laa.local_artist_id = ?)) \
         AND (? IS NULL OR ("
        + ALBUM_RELEASE_YEAR + " >= ? AND " + ALBUM_RELEASE_YEAR + " < ? + 10)) \
         AND (? IS NULL OR (instr(?, ',' || COALESCE(a.primary_format, '') || ',') > 0) = ?) \
         AND (? IS NULL OR (a.indexed_track_count > ?) = ?) \
         AND (? IS NULL OR " + (rated_within!("album", "a.id"))
        + ") AND (? IS NULL OR a.id IN (SELECT value FROM json_each(?))) \
         AND (? IS NULL OR a.id IN ( \
             SELECT tg.local_album_id \
             FROM local_track_genres g \
             CROSS JOIN local_tracks tg ON tg.id = g.local_track_id AND tg.availability = 'indexed' \
             WHERE g.folded_name = ? \
         )) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " >= ?) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " <= ?) \
         AND (? IS NULL OR (instr(?, ',' || LOWER(COALESCE(a.primary_format, '')) || ',') > 0) = ?)";
    fragment VIEW_ALBUM_FILTER_EXISTS = (owned_album!("a"))
        + " AND (? IS NULL OR a.title_folded LIKE ? ESCAPE '\\' \
         OR a.album_artist_name_folded LIKE ? ESCAPE '\\') \
         AND (? IS NULL OR a.album_artist_id = ? \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         WHERE laa.local_album_id = a.id AND laa.local_artist_id = ?)) \
         AND (? IS NULL OR ("
        + ALBUM_RELEASE_YEAR + " >= ? AND " + ALBUM_RELEASE_YEAR + " < ? + 10)) \
         AND (? IS NULL OR (instr(?, ',' || COALESCE(a.primary_format, '') || ',') > 0) = ?) \
         AND (? IS NULL OR (a.indexed_track_count > ?) = ?) \
         AND (? IS NULL OR " + (rated_within!("album", "a.id"))
        + ") AND (? IS NULL OR a.id IN (SELECT value FROM json_each(?))) \
         AND (? IS NULL OR EXISTS ( \
             SELECT 1 FROM local_tracks tg INDEXED BY idx_local_tracks_album_availability \
             CROSS JOIN local_track_genres g ON g.local_track_id = tg.id \
             WHERE tg.local_album_id = a.id AND tg.availability = 'indexed' AND g.folded_name = ? \
         )) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " >= ?) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " <= ?) \
         AND (? IS NULL OR (instr(?, ',' || LOWER(COALESCE(a.primary_format, '')) || ',') > 0) = ?)";
    /// Whether an album can be in nobody's library at all: none is while a
    /// whole-library account has removed nothing.
    pub(super) ANY_IN_NOBODYS = "SELECT NOT EXISTS (SELECT 1 FROM auth_users u \
         WHERE u.library_mode = 'whole' AND NOT EXISTS (SELECT 1 FROM library_user_albums m \
         WHERE m.user_id = u.id AND m.state = 'removed'))";
    /// Hidden album ids for a whole-library person (`removed`, plus `asked`
    /// while `:view_open = 0`), hitting the partial indexes once per request.
    pub(super) VIEW_HIDDEN_ALBUM_IDS = "SELECT vm.local_album_id FROM library_user_albums vm \
         WHERE vm.user_id = :view_user AND vm.state = 'removed' \
         UNION ALL SELECT vm.local_album_id FROM library_user_albums vm \
         WHERE :view_open = 0 AND vm.user_id = :view_user AND vm.state = 'asked'";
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
    /// Lean unfiltered narrowed artist letter counts over `Members` or `Removed`
    /// without computing per-artist album/track sums.
    family VIEW_ARTIST_LETTERS = view_artist_letters;
    /// Combined single-pass left-out stats delta (removed albums, emptied
    /// artists, and per-format track counts & bytes) sharing one `view_albums` CTE.
    family VIEW_STATS_DELTA = view_stats_delta;
    /// One row of [`VIEW_STATS_DELTA`]: `format = None` carries `(removed_albums,
    /// emptied_artists)`, `format = Some(fmt)` carries `(tracks, bytes)`.
    pub(super) row StatsDeltaRow for family [view_stats_delta] {
        format: Option<String>,
        first: i64,
        second: i64,
    }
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
    pub(crate) row FavoriteArtistTotalsRow for family [view_favorite_artist_totals] {
        total: i64,
        led: i64,
        contributors: i64,
    }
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
    /// Same as [`VIEW_FAVORITE_COUNTS`] for small `Members`/`Removed` views
    /// (`<= 300` albums), materializing the small album set once instead of
    /// probing every favorited artist's catalog albums.
    family VIEW_FAVORITE_COUNTS_SMALL = view_favorite_counts_small;
    /// Streamable tracks picked at random, of any year or of some.
    family VIEW_RANDOM_TRACKS = view_random_tracks;
    family VIEW_RANDOM_YEAR_TRACKS = view_random_year_tracks;
    /// How many listed albums an artist leads: that page's binds, -1 last.
    family VIEW_LED_ALBUM_COUNT = view_led_album_count;
    /// How many albums an artist appears on: that page's binds, -1 last.
    family VIEW_APPEARANCE_COUNT = view_appearance_count;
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

/// Lean unfiltered narrowed track letter counts over `Members`, `RestAlbums`,
/// or `Removed`, checking `owned_album!` once per album via `tally_tracks_from`
/// and bucketing directly without `ORDER BY`, `TRACK_FILTER`, or smart CTEs.
pub(crate) fn view_track_letters(sort: ViewTrackLetterSort, lead: ViewCountLead) -> String {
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

/// Lean unfiltered narrowed artist letter counts over `Members` or `Removed`:
/// deduplicates artist ids across the view's albums directly instead of summing
/// album/appearance/track counts in `ArtistTally`.
pub(crate) fn view_artist_letters(scope: WebArtistScope, lead: ViewOffsetLead) -> String {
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

/// Combined single-pass left-out stats delta sharing one `MATERIALIZED view_albums`
/// CTE for removed/rest album count, emptied artist count, and per-format track
/// counts & bytes.
pub(crate) fn view_stats_delta(lead: ViewEmptiedLead) -> String {
    format!(
        "WITH {} \
         SELECT NULL AS format, \
                (SELECT COUNT(*) FROM view_albums) AS first, \
                (SELECT COUNT(*) FROM view_counts v \
                 CROSS JOIN library_artist_counts c ON c.local_artist_id = v.artist_id \
                 WHERE c.album_count <= v.album_count \
                   AND c.appearance_count <= v.appearance_count) AS second \
         UNION ALL \
         SELECT LOWER({}) AS format, COUNT(*) AS first, \
                COALESCE(SUM(t.file_size_bytes), 0) AS second \
         FROM view_albums va \
         CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
           ON t.local_album_id = va.id \
         WHERE t.availability = 'indexed' GROUP BY 1",
        view_counts_cte(lead.lead(), false, false, ViewCountKind::Both),
        track_codec!("t"),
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
pub(crate) fn view_track_page(
    sort: ViewTrackSort,
    shape: ViewPageShape,
    lead: ViewPageLead,
) -> String {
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

/// Single-statement whole-library few-removal track offset page: finds the
/// unfiltered server key `k0` at `OFFSET ?` on the covering sort index (zero
/// filter predicates), counts removed tracks strictly before `k0`, then reads
/// `LIMIT ? OFFSET skipped` visible tracks `>= k0` and hydrates only the page.
pub(crate) fn view_track_few_removed_offset_page(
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

/// Lean format-filtered narrowed track page (`without = false` keeps formats
/// in the comma-wrapped list; `without = true` excludes them).
pub(crate) fn view_track_format_page(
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
pub(crate) fn view_track_words_page(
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
        rule.on("t", "local_album_id"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean FTS word-search narrowed track count driving from `local_tracks_fts`.
pub(crate) fn view_track_words_count(short: ListLen, rule: ViewWalkRule) -> String {
    format!(
        "SELECT COUNT(*) FROM local_tracks t WHERE +{}{TRACK_SCOPE}{}",
        track_words(short),
        rule.on("t", "local_album_id"),
    )
}

/// Lean favorite track page with mode-split view rule.
pub(crate) fn view_favorite_track_page(
    sort: ViewFavTrackSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = track_keys(sort.sort(), shape.descending);
    let inner = format!(
        "SELECT {} FROM {FAVORITE_TRACKS} WHERE +{LIVE_TRACK_WALK}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        rule.on("t", "local_album_id"),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    );
    hydrate_track_page(&keys, &inner)
}

/// Lean favorite track count with mode-split view rule.
pub(crate) fn view_favorite_track_count(rule: ViewWalkRule) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_TRACKS} WHERE {LIVE_TRACK_WALK}{}",
        rule.on("t", "local_album_id"),
    )
}

/// Lean single-genre seeded narrowed track page: drives straight from
/// `local_track_genres` without the 7-way smart seed UNION, residual CTE, or
/// redundant genre re-check, then hydrates only the `LIMIT` winners.
pub(crate) fn view_genre_seeded_track_page(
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
        rule.on("t", "local_album_id"),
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
/// `idx_local_artists_folded` directly without joining `library_artist_counts`
/// or smart CTEs.
pub(crate) fn view_artist_by_name_page(
    scope: WebArtistScope,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = favorite_artist_keys(ArtistSort::Name, shape.descending);
    let in_view = artist_in_view_scope(scope, rule);
    format!(
        "SELECT {} FROM local_artists r INDEXED BY idx_local_artists_folded \
         WHERE r.retired_into_artist_id IS NULL AND {in_view}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, shape.after_cursor),
        order_by(&keys),
    )
}

/// Lean favorite artist page with mode-split view rule, checking only the
/// user's favorited artists instead of materializing `ArtistTally`.
pub(crate) fn view_favorite_artist_page(
    scope: WebArtistScope,
    sort: ViewFavArtistSort,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = favorite_artist_keys(sort.sort(), shape.descending);
    let in_view = artist_in_view_scope(scope, rule);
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
pub(crate) fn view_favorite_artist_totals(rule: ViewWalkRule) -> String {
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
pub(crate) fn view_artist_min_tracks_page(
    scope: WebArtistScope,
    shape: ViewPageShape,
    rule: ViewWalkRule,
) -> String {
    let keys = favorite_artist_keys(ArtistSort::Name, shape.descending);
    let owned_mla = owned_album!("mla");
    let rule_mla = rule.on("mla", "id");
    let rule_map = rule.on("map", "local_album_id");
    let co_led = artist_led_tracks_over("r.id", &rule_mla, &rule.on("mlb", "id"));
    let led = || {
        format!(
            "(s.album_count > 0 AND ( \
                (SELECT COALESCE(SUM(mla.indexed_track_count), 0) FROM local_albums mla \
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
            "(s.appearance_count > 0 AND (SELECT COALESCE(SUM(map.indexed_tracks), 0) \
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
        "SELECT {} FROM local_artists r INDEXED BY idx_local_artists_folded \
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
pub(crate) fn view_artist_count_page(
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
             FROM cur CROSS JOIN library_artist_counts c INDEXED BY {index} \
             WHERE ({neg_col}, c.folded_name, c.local_artist_id) > (cur.neg, cur.name, cur.id) \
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

/// Albums per primary format, as `ALBUM_FORMAT_COUNTS`. Skips `ORDER BY` on
/// complement leads (`Removed`/`RestAlbums`) because `subtract_tallies` sorts.
pub(crate) fn view_album_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return ALBUM_FORMAT_COUNTS.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    let order = if matches!(tally, ViewTally::Removed | ViewTally::RestAlbums) {
        ""
    } else {
        " ORDER BY 2 DESC, 1"
    };
    format!(
        "SELECT a.primary_format AS format, COUNT(*) AS albums FROM {from} \
         WHERE {} AND a.primary_format IS NOT NULL{clause} GROUP BY 1{order}",
        owned_album!("a"),
    )
}

/// Album-first tracks source for tally queries (`Members|Removed` join
/// `local_albums` once per album instead of re-checking retirement per track).
fn tally_tracks_from(tally: ViewTally) -> (String, String) {
    match tally {
        ViewTally::Members | ViewTally::Removed => {
            let (albums_from, clause) = tally.lead().albums();
            (
                format!(
                    "{albums_from} CROSS JOIN local_tracks t \
                     INDEXED BY idx_local_tracks_album_availability ON t.local_album_id = a.id"
                ),
                format!(
                    "{} AND t.availability = 'indexed'{clause}",
                    owned_album!("a")
                ),
            )
        }
        // `RestAlbums` and `Nobody` already filter `va` through `owned_album!`.
        ViewTally::RestAlbums | ViewTally::Nobody => {
            let (from, clause) = tally.lead().tracks();
            (
                from.to_owned(),
                format!("t.availability = 'indexed'{clause}"),
            )
        }
        ViewTally::Everything => unreachable!(),
    }
}

/// Genres with their tracks and albums, as `GENRES`.
pub(crate) fn view_genres(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return GENRES.text().to_owned();
    }
    let (from, where_clause) = tally_tracks_from(tally);
    format!(
        "SELECT g.folded_name AS folded_name, MIN(g.name) AS name, COUNT(*) AS track_count, \
         COUNT(DISTINCT t.local_album_id) AS album_count \
         FROM {from} CROSS JOIN local_track_genres g ON g.local_track_id = t.id \
         WHERE {where_clause} GROUP BY g.folded_name ORDER BY track_count DESC, name ASC"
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
    let (from, where_clause) = tally_tracks_from(tally);
    format!(
        "SELECT LOWER({}) AS format, COUNT(*) AS tracks, \
         COALESCE(SUM(t.file_size_bytes), 0) AS bytes \
         FROM {from} WHERE {where_clause} GROUP BY 1",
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
            owned_album_indexed!("a"),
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

/// Random tracks from the person's own or removed albums (all years, or `t.year BETWEEN ? AND ?`).
pub(crate) fn view_random_tracks(pick: RandomPick) -> String {
    let (lead, years) = match pick {
        RandomPick::Members => (ViewLead::Members, ""),
        RandomPick::MembersOfYears => (ViewLead::Members, " AND t.year BETWEEN ? AND ?"),
        RandomPick::Removed => (ViewLead::Removed, ""),
        RandomPick::RemovedOfYears => (ViewLead::Removed, " AND t.year BETWEEN ? AND ?"),
    };
    let (from, clause) = lead.tracks();
    format!(
        "SELECT t.id FROM {from} WHERE {LIVE_TRACK_WALK}{clause}{years} ORDER BY random() LIMIT ?"
    )
}

/// Random tracks from a year span (`t.year BETWEEN ? AND ?`) filtered by `rule`.
/// When `sampled` is true, over-fetches `LIMIT ?` from the year index before
/// filtering (for high-share views) and returns `LIMIT ?`.
pub(crate) fn view_random_year_tracks(sampled: bool, rule: ViewWalkRule) -> String {
    if sampled {
        return format!(
            "SELECT p.id FROM ( \
                 SELECT t.id, t.local_album_id \
                 FROM local_tracks t INDEXED BY idx_local_tracks_year_id \
                 WHERE {LIVE_TRACK_WALK} AND t.year BETWEEN ? AND ? \
                 ORDER BY random() LIMIT ? \
             ) p WHERE 1=1{} LIMIT ?",
            rule.on("p", "local_album_id"),
        );
    }
    format!(
        "SELECT t.id FROM local_tracks t INDEXED BY idx_local_tracks_year_id \
         WHERE {LIVE_TRACK_WALK}{} AND t.year BETWEEN ? AND ? ORDER BY random() LIMIT ?",
        rule.on("t", "local_album_id"),
    )
}

/// [`VIEW_FAVORITE_COUNTS`] for the mode-split rule. Few-removal whole views
/// (`WalkWholeNotIn`) materialize the small partial-index hidden set once and
/// probe it across all three arms; `WalkOwn` joins `library_user_albums`
/// directly on albums/tracks to avoid correlated subquery overhead; other
/// narrowed rules evaluate the view rule before `local_albums` checks and join
/// `library_artist_counts` directly (it already excludes retired artists).
pub(crate) fn view_favorite_counts(rule: ViewWalkRule) -> String {
    if rule == ViewWalkRule::WalkWholeNotIn {
        let hidden_subquery = view_whole_not_in_album!("@", "id");
        let hidden_select = hidden_subquery
            .strip_prefix("@.id NOT IN (")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(hidden_subquery);
        let leads_hidden = format!(
            "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = s.local_artist_id \
              AND {} AND la.id NOT IN (SELECT id FROM hidden)) \
              OR EXISTS (SELECT 1 FROM local_album_artists laa \
              JOIN local_albums lb ON lb.id = laa.local_album_id \
              WHERE laa.local_artist_id = s.local_artist_id \
              AND lb.album_artist_id != s.local_artist_id AND {} \
              AND lb.id NOT IN (SELECT id FROM hidden)))",
            owned_album_indexed!("la"),
            owned_album!("lb"),
        );
        let appears_hidden = "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
              WHERE pa.local_artist_id = s.local_artist_id AND pa.appearance = 1 \
              AND pa.local_album_id NOT IN (SELECT id FROM hidden))";
        return format!(
            "WITH hidden(id) AS MATERIALIZED ({hidden_select}) \
             SELECT 'album' AS kind, COUNT(*) AS total FROM {FAVORITE_ALBUMS} \
             WHERE {} AND fav.item_id NOT IN (SELECT id FROM hidden) \
             UNION ALL SELECT 'track', COUNT(*) FROM {FAVORITE_TRACKS} \
             CROSS JOIN local_albums ta ON ta.id = t.local_album_id \
             WHERE t.availability = 'indexed' AND t.local_album_id NOT IN (SELECT id FROM hidden) \
               AND ta.retired_into_album_id IS NULL \
             UNION ALL SELECT 'artist', COUNT(*) FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
               AND ((s.album_count > 0 AND {leads_hidden}) \
                 OR (s.appearance_count > 0 AND {appears_hidden}))",
            owned_album!("a"),
        );
    }
    let artist_arm = match rule {
        ViewWalkRule::Everything => format!(
            "FROM {FAVORITE_ARTISTS} CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id"
        ),
        ViewWalkRule::WalkOwn => format!(
            "FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
               AND ((s.album_count > 0 AND ( \
                 EXISTS (SELECT 1 FROM local_albums la \
                   CROSS JOIN library_user_albums vm ON vm.local_album_id = la.id AND {} \
                   WHERE la.album_artist_id = s.local_artist_id AND {}) \
                 OR EXISTS (SELECT 1 FROM local_album_artists laa \
                   CROSS JOIN library_user_albums vm ON vm.local_album_id = laa.local_album_id AND {} \
                   CROSS JOIN local_albums lb ON lb.id = laa.local_album_id \
                   WHERE laa.local_artist_id = s.local_artist_id \
                     AND lb.album_artist_id != s.local_artist_id AND {}) \
               )) OR (s.appearance_count > 0 AND EXISTS ( \
                 SELECT 1 FROM library_artist_album_credits pa \
                   CROSS JOIN library_user_albums vm ON vm.local_album_id = pa.local_album_id AND {} \
                   WHERE pa.local_artist_id = s.local_artist_id AND pa.appearance = 1 \
               )))",
            member_rows!("vm"),
            owned_album_indexed!("la"),
            member_rows!("vm"),
            owned_album!("lb"),
            member_rows!("vm"),
        ),
        _ => format!(
            "FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.user_id = ? AND fav.item_kind = 'artist' \
               AND ((s.album_count > 0 AND {}) OR (s.appearance_count > 0 AND {}))",
            rule.leads().replace("r.id", "s.local_artist_id"),
            rule.appears().replace("r.id", "s.local_artist_id"),
        ),
    };
    let (album_arm, tracks_arm) = match rule {
        ViewWalkRule::Everything => (
            format!("FROM {FAVORITE_ALBUMS} WHERE 1=1 AND {}", owned_album!("a")),
            format!("FROM {FAVORITE_TRACKS} WHERE {LIVE_TRACK}"),
        ),
        ViewWalkRule::WalkOwn => (
            format!(
                "FROM catalog_user_favorites fav \
                 CROSS JOIN library_user_albums vm ON vm.local_album_id = fav.item_id AND {} \
                 CROSS JOIN local_albums a ON a.id = fav.item_id \
                 WHERE fav.user_id = ? AND fav.item_kind = 'album' AND {}",
                member_rows!("vm"),
                owned_album!("a"),
            ),
            format!(
                "FROM {FAVORITE_TRACKS} \
                 CROSS JOIN library_user_albums vm ON vm.local_album_id = t.local_album_id AND {} \
                 CROSS JOIN local_albums ta ON ta.id = t.local_album_id \
                 WHERE t.availability = 'indexed' AND ta.retired_into_album_id IS NULL",
                member_rows!("vm"),
            ),
        ),
        _ => (
            format!(
                "FROM {FAVORITE_ALBUMS} WHERE 1=1{} AND {}",
                rule.on("fav", "item_id"),
                owned_album!("a"),
            ),
            format!(
                "FROM {FAVORITE_TRACKS} \
                 CROSS JOIN local_albums ta ON ta.id = t.local_album_id \
                 WHERE t.availability = 'indexed'{} AND ta.retired_into_album_id IS NULL",
                rule.on("t", "local_album_id"),
            ),
        ),
    };
    format!(
        "SELECT 'album' AS kind, COUNT(*) AS total {album_arm} \
         UNION ALL SELECT 'track', COUNT(*) {tracks_arm} \
         UNION ALL SELECT 'artist', COUNT(*) {artist_arm}",
    )
}

/// [`VIEW_FAVORITE_COUNTS`] for small `Members` / `Removed` views:
/// materializes the small visible album set once instead of probing every
/// favorited artist's catalog albums (`view_albums` already enforces
/// `owned_album!`, so album/track/artist arms skip redundant catalog checks).
pub(crate) fn view_favorite_counts_small(lead: ViewOffsetLead) -> String {
    let (from, clause) = lead.lead().albums();
    format!(
        "WITH view_albums(id, leader) AS MATERIALIZED ( \
             SELECT a.id, a.album_artist_id FROM {from} WHERE {}{clause} \
         ) \
         SELECT 'album' AS kind, COUNT(*) AS total FROM catalog_user_favorites fav \
         WHERE fav.user_id = ? AND fav.item_kind = 'album' \
           AND fav.item_id IN (SELECT id FROM view_albums) \
         UNION ALL SELECT 'track', COUNT(*) FROM {FAVORITE_TRACKS} \
         WHERE t.availability = 'indexed' AND t.local_album_id IN (SELECT id FROM view_albums) \
         UNION ALL SELECT 'artist', COUNT(*) FROM {FAVORITE_ARTISTS} \
         WHERE r.retired_into_artist_id IS NULL AND r.id IN ( \
             SELECT va.leader FROM view_albums va \
             UNION ALL SELECT laa.local_artist_id FROM view_albums va \
             CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
             UNION ALL SELECT p.local_artist_id FROM view_albums va \
             CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
             WHERE +p.appearance = 1 \
         )",
        owned_album!("a"),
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
