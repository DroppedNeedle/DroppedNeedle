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

use crate::local::sql::{
    ALBUM_RELEASE_YEAR, ARTIST_SONGS_FROM, ARTIST_SONGS_ORDER, OrderKey, TRACK_COLUMNS,
    TRACK_LOOKUPS, owned_album, owned_album_indexed, rated_within,
};
use droppedneedle_library::holdings::sql::Keep;
use droppedneedle_library::identity::owns_group_exists;
use droppedneedle_library::{
    hidden_from_whole, in_nobodys_library, mark_hides, member_rows, view_hides_track,
    view_own_in_album, view_own_sees_album, view_sees_album, view_sees_row, view_whole_hides_album,
    view_whole_not_in_album, view_whole_sees_album, whole_hidden_album_ids,
};

pub use super::albums::sql::*;
pub use super::artists::sql::*;
pub(crate) use super::tallies::sql::*;
pub use super::tracks::sql::*;

droppedneedle_kernel::sql_choice! {
    /// Which albums a statement keeps.
    pub enum ViewRule {
        /// Every album the server holds: the statement without the rule.
        Everything,
        /// The ones the person's library shows.
        Mine,
        /// The ones it does not show.
        NotMine,
        /// The ones no account's library shows.
        Nobody,
        /// [`Self::Mine`] for a person who does not see every song of the
        /// albums their library shows.
        MineSongs,
        /// [`Self::NotMine`] for such a person: also the songs of their
        /// albums they do not see.
        NotMineSongs,
    }
}

impl ViewRule {
    /// The rule on the track alias `track`, as ` AND ...`.
    pub(crate) fn on_track(self, track: &str) -> String {
        let album = format!("{track}.local_album_id");
        match self {
            Self::Everything | Self::Mine | Self::NotMine | Self::Nobody => self.on(&album),
            Self::MineSongs => format!("{} AND NOT {}", self.on(&album), hides_track(track)),
            Self::NotMineSongs => format!(
                " AND (NOT ({}) OR {})",
                SEES.replace("@.id", &album),
                hides_track(track)
            ),
        }
    }

    /// The rule on the album id column `album_id`, as ` AND ...`.
    pub fn on(self, album_id: &str) -> String {
        match self {
            Self::Everything => String::new(),
            Self::Mine | Self::MineSongs => format!(" AND {}", SEES.replace("@.id", album_id)),
            Self::NotMine | Self::NotMineSongs => {
                format!(" AND NOT ({})", SEES.replace("@.id", album_id))
            }
            Self::Nobody => format!(
                " AND {}",
                in_nobodys_library!("@").replace("@.id", album_id)
            ),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Which rows a list starts from, and which albums it keeps.
    pub enum ViewLead {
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
        /// [`Self::Walk`], [`Self::Members`] and [`Self::Rest`] over single
        /// songs, for a person who does not see every song of the albums
        /// their library shows. Track lists only.
        WalkSongs,
        MembersSongs,
        RestSongs,
    }
}

impl ViewLead {
    /// The albums this lead keeps, as a rule.
    pub fn rule(self) -> ViewRule {
        match self {
            Self::Everything => ViewRule::Everything,
            Self::Walk | Self::Members => ViewRule::Mine,
            Self::Rest | Self::RestAlbums | Self::Removed => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
            Self::WalkSongs | Self::MembersSongs => ViewRule::MineSongs,
            Self::RestSongs => ViewRule::NotMineSongs,
        }
    }

    /// The lead that keeps the same tracks song by song. The albums a person
    /// does not see hold only a part of the songs they do not see, so every
    /// lead over those becomes a walk.
    pub(crate) fn songs(self) -> Self {
        match self {
            Self::Everything | Self::Nobody => self,
            Self::Walk | Self::WalkSongs => Self::WalkSongs,
            Self::Members | Self::MembersSongs => Self::MembersSongs,
            Self::Rest | Self::RestAlbums | Self::Removed | Self::RestSongs => Self::RestSongs,
        }
    }

    /// The albums `a` a list reads: its `FROM`, and what it adds to the
    /// end of the `WHERE`. The caller keeps its own owned-album test.
    pub fn albums(self) -> (&'static str, String) {
        match self {
            Self::Everything
            | Self::Walk
            | Self::Rest
            | Self::Nobody
            | Self::WalkSongs
            | Self::RestSongs => ("local_albums a", self.rule().on("a.id")),
            Self::RestAlbums => (REST_ALBUMS, self.rule().on("a.id")),
            Self::Members | Self::MembersSongs => (
                PERSONS_ALBUMS,
                concat!(" AND ", member_rows!("mine")).to_owned(),
            ),
            Self::Removed => (PERSONS_ALBUMS, REMOVED_ROWS.to_owned()),
        }
    }

    /// The tracks `t` a list reads, as [`ViewLead::albums`]. The caller
    /// keeps its own live-track test.
    pub fn tracks(self) -> (&'static str, String) {
        match self {
            Self::Everything | Self::Walk | Self::Rest | Self::WalkSongs | Self::RestSongs => {
                ("local_tracks t", self.rule().on_track("t"))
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
            Self::MembersSongs => (
                PERSONS_TRACKS,
                format!(
                    concat!(" AND ", member_rows!("mine"), " AND NOT {}"),
                    hides_track("t")
                ),
            ),
            Self::Removed => (PERSONS_TRACKS, REMOVED_ROWS.to_owned()),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// The albums a total is counted over: a lead that reads every row it
    /// counts, never a walk that stops at a page.
    pub enum ViewTally {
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
        /// Song by song, for a person who does not see every song of the
        /// albums their library shows: theirs from their own albums, theirs
        /// or the others from every track.
        MembersSongs,
        WalkSongs,
        RestSongs,
    }
}

impl ViewTally {
    /// The lead that reads these albums.
    pub fn lead(self) -> ViewLead {
        match self {
            Self::Everything => ViewLead::Everything,
            Self::Members => ViewLead::Members,
            Self::RestAlbums => ViewLead::RestAlbums,
            Self::Removed => ViewLead::Removed,
            Self::Nobody => ViewLead::Nobody,
            Self::MembersSongs => ViewLead::MembersSongs,
            Self::WalkSongs => ViewLead::WalkSongs,
            Self::RestSongs => ViewLead::RestSongs,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Mode-split view rule: `Everything` writes no predicate, `Walk*` splits
    /// `Mine` by library mode and set size so SQLite uses direct
    /// `EXISTS`/`NOT EXISTS` (`LIMIT 1`) or Bloom-filtered `IN`/`NOT IN`, and
    /// `NotMine`/`Nobody` keep the other views.
    pub enum ViewWalkRule {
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
        /// [`Self::WalkOwn`], [`Self::WalkWhole`], [`Self::NotMineOwn`] and
        /// [`Self::NotMineWhole`] for a person who does not see every song
        /// of the albums their library shows.
        WalkOwnSongs,
        WalkWholeSongs,
        NotMineOwnSongs,
        NotMineWholeSongs,
    }
}

impl ViewWalkRule {
    /// The `hidden(id)` CTE materializing the removed album ids of a
    /// few-removal whole library walk, for statements probing it repeatedly.
    pub fn hidden_cte(self) -> Option<String> {
        (self == Self::WalkWholeNotIn).then(|| {
            let ids = whole_hidden_album_ids!();
            format!("hidden(id) AS MATERIALIZED ({ids})")
        })
    }

    /// The predicate on `{table}.{column}`, as ` AND ...` (empty for `Everything`).
    pub fn on(self, table: &str, column: &str) -> String {
        let col = format!("{table}.{column}");
        match self {
            Self::Everything => String::new(),
            Self::WalkOwn | Self::WalkOwnSongs => format!(
                " AND {}",
                view_own_sees_album!("@", "id").replace("@.id", &col)
            ),
            Self::WalkOwnIn => format!(
                " AND {}",
                view_own_in_album!("@", "id").replace("@.id", &col)
            ),
            Self::WalkWhole | Self::WalkWholeSongs => format!(
                " AND {}",
                view_whole_sees_album!("@", "id").replace("@.id", &col)
            ),
            Self::WalkWholeNotIn => format!(
                " AND {}",
                view_whole_not_in_album!("@", "id").replace("@.id", &col)
            ),
            Self::NotMineOwn | Self::NotMineOwnSongs => format!(
                " AND NOT {}",
                view_own_sees_album!("@", "id").replace("@.id", &col)
            ),
            Self::NotMineWhole | Self::NotMineWholeSongs => format!(
                " AND {}",
                view_whole_hides_album!("@", "id").replace("@.id", &col)
            ),
            Self::NotMine => ViewRule::NotMine.on(&col),
            Self::Nobody => ViewRule::Nobody.on(&col),
        }
    }

    /// The rule on the track alias `track`, as ` AND ...`.
    pub(crate) fn on_track(self, track: &str) -> String {
        let album = self.on(track, "local_album_id");
        match self {
            Self::WalkOwnSongs | Self::WalkWholeSongs => {
                format!("{album} AND NOT {}", hides_track(track))
            }
            Self::NotMineOwnSongs | Self::NotMineWholeSongs => format!(
                " AND ({} OR {})",
                album.trim_start_matches(" AND "),
                hides_track(track)
            ),
            _ => album,
        }
    }

    /// Whether the rule keeps a person's songs one by one.
    pub(crate) fn by_song(self) -> bool {
        matches!(self, Self::WalkOwnSongs | Self::WalkWholeSongs)
    }

    /// The streamable songs of album alias `album` the rule keeps.
    pub(crate) fn album_tracks(self, album: &str) -> String {
        self.album_tracks_marked(album, MARKED_ALBUMS)
    }

    /// Like [`Self::album_tracks`], probing `marked` (e.g. a materialized
    /// `marked_albums` CTE) instead of repeating [`MARKED_ALBUMS`].
    pub(crate) fn album_tracks_marked(self, album: &str, marked: &str) -> String {
        if self.by_song() {
            seen_album_tracks_with(album, marked)
        } else {
            format!("{album}.indexed_track_count")
        }
    }

    /// The songs of the kept credit pair `credit`
    /// (`library_artist_album_credits`) the rule keeps.
    pub(crate) fn credit_tracks(self, credit: &str) -> String {
        self.credit_tracks_marked(credit, MARKED_ALBUMS)
    }

    /// Like [`Self::credit_tracks`], probing `marked` (e.g. a materialized
    /// `marked_albums` CTE).
    pub(crate) fn credit_tracks_marked(self, credit: &str, marked: &str) -> String {
        if self.by_song() {
            seen_credit_tracks_with(credit, marked)
        } else {
            format!("{credit}.indexed_tracks")
        }
    }

    /// The rule on the credit pair `credit`, as ` AND ...`: its album, and
    /// song by song one of the artist's songs there.
    pub(crate) fn on_credit(self, credit: &str, hidden: bool) -> String {
        self.on_credit_marked(credit, hidden, MARKED_ALBUMS)
    }

    /// Like [`Self::on_credit`], probing `marked` (e.g. a materialized
    /// `marked_albums` CTE).
    pub(crate) fn on_credit_marked(self, credit: &str, hidden: bool, marked: &str) -> String {
        let album = self.on_with_hidden(credit, "local_album_id", hidden);
        if self.by_song() {
            format!(
                "{album} AND {} > 0",
                seen_credit_tracks_with(credit, marked)
            )
        } else {
            album
        }
    }

    /// [`Self::on`] probing the materialized `hidden` CTE when `hidden` is
    /// set, instead of repeating the removed-album subquery.
    pub fn on_with_hidden(self, table: &str, column: &str, hidden: bool) -> String {
        if hidden {
            debug_assert_eq!(
                self,
                Self::WalkWholeNotIn,
                "hidden CTE needs WalkWholeNotIn"
            );
            return format!(" AND {table}.{column} NOT IN (SELECT id FROM hidden)");
        }
        self.on(table, column)
    }

    /// Whether artist `{artist}` leads an album this rule keeps.
    pub fn leads_on(self, artist: &str, hidden: bool) -> String {
        format!(
            "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = {artist} AND {}{}) \
             OR EXISTS (SELECT 1 FROM local_album_artists laa \
             JOIN local_albums lb ON lb.id = laa.local_album_id \
             WHERE laa.local_artist_id = {artist} AND lb.album_artist_id != {artist} AND {}{}))",
            owned_album_indexed!("la"),
            self.on_with_hidden("la", "id", hidden),
            owned_album!("lb"),
            self.on_with_hidden("lb", "id", hidden),
        )
    }

    /// Whether artist `{artist}` appears, without leading, on an album this
    /// rule keeps.
    pub fn appears_on(self, artist: &str, hidden: bool) -> String {
        format!(
            "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
             WHERE pa.local_artist_id = {artist} AND pa.appearance = 1{})",
            self.on_credit("pa", hidden),
        )
    }

    /// Whether artist `r` leads an album this rule keeps.
    pub fn leads(self) -> String {
        self.leads_on("r.id", false)
    }

    /// Whether artist `r` appears, without leading, on an album this rule keeps.
    pub fn appears(self) -> String {
        self.appears_on("r.id", false)
    }
}

droppedneedle_kernel::sql_choice! {
    /// What a read outside the library lists keeps of the albums it
    /// meets: every one with no view, else the person's library by the rule
    /// for their mode, probed per row.
    pub enum MineRule {
        /// Every album on the server: the statement as it reads with no view.
        Everything,
        /// A whole library less what it removed (`NOT EXISTS`).
        WalkWhole,
        /// An own library (`EXISTS`).
        WalkOwn,
        /// [`Self::WalkWhole`] and [`Self::WalkOwn`] for a person who does
        /// not see every song of the albums their library shows.
        WalkWholeSongs,
        WalkOwnSongs,
    }
}

impl MineRule {
    /// Whether it is a whole library less what it removed.
    pub(crate) fn is_whole(self) -> bool {
        matches!(self, Self::WalkWhole | Self::WalkWholeSongs)
    }

    /// Whether it is an own library.
    pub(crate) fn is_own(self) -> bool {
        matches!(self, Self::WalkOwn | Self::WalkOwnSongs)
    }

    /// The rule on the track alias `track`, as ` AND ...`.
    pub(crate) fn on_track(self, track: &str) -> String {
        self.walk().on_track(track)
    }

    /// The same rule as a list walk applies it.
    pub fn walk(self) -> ViewWalkRule {
        match self {
            Self::Everything => ViewWalkRule::Everything,
            Self::WalkWhole => ViewWalkRule::WalkWhole,
            Self::WalkOwn => ViewWalkRule::WalkOwn,
            Self::WalkWholeSongs => ViewWalkRule::WalkWholeSongs,
            Self::WalkOwnSongs => ViewWalkRule::WalkOwnSongs,
        }
    }

    /// The rule on `table.column`, as ` AND ...` (nothing for `Everything`).
    pub fn on(self, table: &str, column: &str) -> String {
        self.walk().on(table, column)
    }

    /// The rule on `table.column` opening a `WHERE` (nothing for `Everything`).
    pub fn filter(self, table: &str, column: &str) -> String {
        self.on(table, column).replacen(" AND ", " WHERE ", 1)
    }

    /// The albums of an `owns_group!` query `owners` the rule keeps, for
    /// `EXISTS (...)` or `NOT EXISTS (...)`.
    pub fn held_by(self, owners: &str) -> String {
        owns_group_exists(owners, &self.on("ogb", "id"))
    }

    /// A statement's finished text: as written with no view, else with its
    /// numbered binds made plain, so the rule's named binds never share a
    /// number with them. [`bind_order`] says which value each plain bind
    /// takes.
    pub fn text(self, text: String) -> String {
        if self == Self::Everything {
            return text;
        }
        let mut plain = String::with_capacity(text.len());
        let mut from = 0;
        for (at, end, _) in numbered_binds(&text) {
            plain.push_str(&text[from..=at]);
            from = end;
        }
        plain.push_str(&text[from..]);
        plain
    }
}

/// `owned_artist!` over artist alias `artist`, counting only the albums
/// `rule` keeps: live and credited as an album artist on one of them.
pub fn owned_artist_kept(artist: &str, rule: MineRule) -> String {
    format!(
        "({artist}.retired_into_artist_id IS NULL AND (EXISTS (SELECT 1 FROM local_albums oa \
         WHERE oa.album_artist_id = {artist}.id AND {}{}) OR EXISTS (SELECT 1 \
         FROM local_album_artists oc JOIN local_albums ob ON ob.id = oc.local_album_id \
         WHERE oc.local_artist_id = {artist}.id AND {}{})))",
        owned_album!("oa"),
        rule.on("oa", "id"),
        owned_album!("ob"),
        rule.on("ob", "id"),
    )
}

/// The value each bind of `text` takes, in the order it reads them: `?N`
/// takes value `N` (from 1), a plain `?` the one after the highest taken.
pub fn bind_order(text: &str) -> Vec<usize> {
    let mut highest = 0;
    numbered_binds(text)
        .map(|(_, _, number)| {
            let value = number.unwrap_or(highest + 1);
            highest = highest.max(value);
            value
        })
        .collect()
}

/// Each bind `?` or `?N` of `text` outside quoted literals: where its `?`
/// is, where it ends and its number.
fn numbered_binds(text: &str) -> impl Iterator<Item = (usize, usize, Option<usize>)> + '_ {
    let bytes = text.as_bytes();
    let mut quoted = false;
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() {
            let here = at;
            at += 1;
            match bytes[here] {
                b'\'' => quoted = !quoted,
                b'?' if !quoted => {
                    while at < bytes.len() && bytes[at].is_ascii_digit() {
                        at += 1;
                    }
                    return Some((here, at, text[here + 1..at].parse().ok()));
                }
                _ => {}
            }
        }
        None
    })
}

droppedneedle_kernel::sql_choice! {
    /// Narrowed leads that read lean pages through an index (never a full
    /// table scan), splitting `Walk` by library mode and set size so SQLite
    /// uses direct `EXISTS`/`NOT EXISTS` or a Bloom-filtered `IN`/`NOT IN`.
    pub enum ViewPageLead {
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
    pub fn walk_rule(self) -> Option<ViewWalkRule> {
        match self {
            Self::WalkOwn => Some(ViewWalkRule::WalkOwn),
            Self::WalkOwnIn => Some(ViewWalkRule::WalkOwnIn),
            Self::WalkWhole => Some(ViewWalkRule::WalkWhole),
            Self::WalkWholeNotIn => Some(ViewWalkRule::WalkWholeNotIn),
            Self::RestOwn => Some(ViewWalkRule::NotMineOwn),
            Self::Members | Self::Removed => None,
        }
    }

    pub fn is_walk(self) -> bool {
        self.walk_rule().is_some()
    }

    pub fn albums(self) -> (&'static str, String) {
        if let Some(rule) = self.walk_rule() {
            return ("local_albums a", rule.on("a", "id"));
        }
        match self {
            Self::Members => ViewLead::Members.albums(),
            Self::Removed => ViewLead::Removed.albums(),
            _ => unreachable!(),
        }
    }

    pub fn tracks(self) -> (&'static str, String) {
        if let Some(rule) = self.walk_rule() {
            return ("local_tracks t", rule.on_track("t"));
        }
        match self {
            Self::Members => ViewLead::Members.tracks(),
            Self::Removed => ViewLead::Removed.tracks(),
            _ => unreachable!(),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Album-driven leads that can serve a track offset page in one sort pass.
    pub enum ViewOffsetLead {
        /// The person's own albums.
        Members,
        /// The albums a whole-library person removed.
        Removed,
    }
}

impl ViewOffsetLead {
    pub fn from_lead(lead: ViewLead) -> Option<Self> {
        match lead {
            ViewLead::Members => Some(Self::Members),
            ViewLead::Removed => Some(Self::Removed),
            _ => None,
        }
    }

    pub fn lead(self) -> ViewLead {
        match self {
            Self::Members => ViewLead::Members,
            Self::Removed => ViewLead::Removed,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Left-out album leads for single-pass stats delta counts.
    pub enum ViewEmptiedLead {
        /// The albums a whole-library person removed.
        Removed,
        /// Every album an own library does not see.
        RestAlbums,
    }
}

impl ViewEmptiedLead {
    pub fn lead(self) -> ViewLead {
        match self {
            Self::Removed => ViewLead::Removed,
            Self::RestAlbums => ViewLead::RestAlbums,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Direction and cursor state for lean narrowed pages.
    pub struct ViewPageShape {
        pub descending: bool,
        pub after_cursor: bool,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Single-variant choice carrying `WalkWholeNotIn` so the leak sentinel
    /// enumerates single-statement few-removal offset pages as whole-library `Mine`.
    pub enum ViewFewRemoved {
        WalkWholeNotIn,
    }
}

droppedneedle_kernel::sql_choice! {
    /// Narrowed leads that count unfiltered tracks via `local_albums.indexed_track_count`.
    pub enum ViewCountLead {
        /// The person's own albums.
        Members,
        /// Every album the person does not see.
        RestAlbums,
        /// The albums a whole-library person removed.
        Removed,
    }
}

impl ViewCountLead {
    pub fn from_lead(lead: ViewLead) -> Option<Self> {
        match lead {
            ViewLead::Members => Some(Self::Members),
            ViewLead::RestAlbums => Some(Self::RestAlbums),
            ViewLead::Removed => Some(Self::Removed),
            _ => None,
        }
    }

    pub fn lead(self) -> ViewLead {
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
pub fn hydrate_track_page(keys: &[OrderKey], inner: &str) -> String {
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
pub fn outer_key_parts(keys: &[OrderKey]) -> (String, String) {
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

/// Strictly-before tuple predicate against CTE columns `{cte}.k0, ...`, exact
/// mirror of `local::sql::after` for both single- and mixed-direction keys.
pub fn before_cte(keys: &[OrderKey], cte: &str) -> String {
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
pub fn at_or_after_cte(keys: &[OrderKey], cte: &str) -> String {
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
    pub fragment PERSONS_ALBUMS =
        "library_user_albums mine CROSS JOIN local_albums a ON a.id = mine.local_album_id";
    /// A person's rows as the tracks a list starts from.
    pub fragment PERSONS_TRACKS = "library_user_albums mine \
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
    /// The rows of the albums a whole library hides.
    pub fragment REMOVED_ROWS = (concat!(
        " AND mine.user_id = :view_user AND ",
        hidden_from_whole!("mine")
    ));
    /// Narrowed plain-toolbar album filter matching `local::sql::ALBUM_FILTER`'s
    /// 30 binds, replacing the `local_tracks` min-tracks probe with O(1)
    /// `a.indexed_track_count > ?` maintained by migration 0232.
    pub fragment VIEW_ALBUM_FILTER = (owned_album!("a"))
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
    pub fragment VIEW_ALBUM_FILTER_EXISTS = (owned_album!("a"))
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
    pub ANY_IN_NOBODYS = "SELECT NOT EXISTS (SELECT 1 FROM auth_users u \
         WHERE u.library_mode = 'whole' AND NOT EXISTS (SELECT 1 FROM library_user_albums m \
         WHERE m.user_id = u.id AND " + (hidden_from_whole!("m")) + "))";
    /// The album ids a whole library hides, read once per request.
    pub VIEW_HIDDEN_ALBUM_IDS = (whole_hidden_album_ids!());
    /// Which of a JSON list of tracks (`?`) the person does not see though
    /// their library shows the album, and whether each waits for an admin.
    pub(super) HIDDEN_AMONG = (concat!(
        "SELECT t.id AS track_id, hm.state = 'asked' AS asked FROM json_each(?) q \
         CROSS JOIN library_user_track_marks hm \
         ON hm.user_id = :view_user AND hm.local_track_id = q.value \
         JOIN local_tracks t ON t.id = hm.local_track_id WHERE ",
        mark_hides!("hm"),
        " AND ",
        view_sees_album!("t", "local_album_id")
    ));
    pub(super) row HiddenTrack for [HIDDEN_AMONG] {
        track_id: String,
        asked: bool,
    }
    /// The streamable songs of each of a JSON list of albums (`?`) the person
    /// does not see though their library shows the album.
    pub(super) HIDDEN_ON_ALBUMS = (concat!(
        "SELECT t.local_album_id AS album_id, COUNT(*) AS tracks, \
         COALESCE(SUM(t.duration_seconds), 0.0) AS seconds, \
         COALESCE(SUM(t.file_size_bytes), 0) AS bytes \
         FROM json_each(?) q CROSS JOIN local_tracks t \
         INDEXED BY idx_local_tracks_album_availability \
         ON t.local_album_id = q.value AND t.availability = 'indexed' WHERE ",
        view_hides_track!("t"),
        " AND ",
        view_sees_album!("t", "local_album_id"),
        " GROUP BY t.local_album_id"
    ));
    pub(super) row HiddenSongs for [HIDDEN_ON_ALBUMS] {
        album_id: String,
        tracks: i64,
        seconds: f64,
        bytes: i64,
    }
    /// The albums with a single-song mark the person does not see (`by_album = 0`),
    /// driven from `idx_library_user_track_marks_single` so whole-removed albums'
    /// `by_album = 1` marks are never scanned.
    fragment MARKED_ALBUMS = (concat!(
        "(SELECT mt.local_album_id FROM library_user_track_marks km \
         INDEXED BY idx_library_user_track_marks_single \
         CROSS JOIN local_tracks mt ON mt.id = km.local_track_id \
         WHERE km.user_id = :view_user AND km.by_album = 0 AND ",
        mark_hides!("km"),
        ")"
    ));
    /// The albums an own library holds, read once per request.
    pub VIEW_MEMBER_ALBUM_IDS = (concat!(
        "SELECT vm.local_album_id FROM library_user_albums vm WHERE ",
        member_rows!("vm")
    ));
    /// Where each of a JSON list of albums (`?`) stands for the person:
    /// whether their library shows it, and whether they asked for it.
    pub ALBUM_PLACES = (concat!(
        "SELECT q.value AS album_id, ",
        view_sees_row!("vm"),
        " AS seen, COALESCE(vm.state = 'asked', 0) AS asked \
         FROM json_each(?) q \
         LEFT JOIN library_user_albums vm \
         ON vm.user_id = :view_user AND vm.local_album_id = q.value"
    ));
    pub row AlbumPlaceRow for [ALBUM_PLACES] {
        album_id: String,
        seen: bool,
        asked: bool,
    }
    /// The newest albums of an own library, by when each joined it.
    pub OWN_RECENT_ALBUM_IDS = (concat!(
        "SELECT a.id FROM library_user_albums mine INDEXED BY idx_library_user_albums_changed \
         CROSS JOIN local_albums a ON a.id = mine.local_album_id WHERE ",
        member_rows!("mine"), " AND ", owned_album!("a"),
        " ORDER BY mine.changed_at DESC, mine.local_album_id DESC LIMIT ?"
    ));
    /// The newest albums a whole library shows, walking the creation index.
    pub VIEW_RECENT_ALBUM_IDS = (concat!(
        "SELECT a.id FROM local_albums a WHERE ", owned_album!("a"), " AND ",
        view_sees_album!("a", "id"), " ORDER BY a.created_at DESC, a.id DESC LIMIT ?"
    ));
}

/// Whether the person does not see the track alias `track` itself on an album
/// their library shows.
fn hides_track(track: &str) -> String {
    view_hides_track!("@").replace("@.id", &format!("{track}.id"))
}

/// Materialized CTE of album ids carrying at least one `by_album = 0` hidden
/// track mark for `:view_user`, shared across all branches of a `WITH` query.
pub(crate) fn marked_albums_cte() -> String {
    format!(
        "marked_albums(id) AS MATERIALIZED (SELECT DISTINCT mt.local_album_id \
         FROM library_user_track_marks km \
         INDEXED BY idx_library_user_track_marks_single \
         CROSS JOIN local_tracks mt ON mt.id = km.local_track_id \
         WHERE km.user_id = :view_user AND km.by_album = 0 AND {})",
        mark_hides!("km"),
    )
}

/// The streamable songs of album alias `album` the person sees, probing
/// `marked` (either [`MARKED_ALBUMS`] or `(SELECT id FROM marked_albums)`).
pub(crate) fn seen_album_tracks_with(album: &str, marked: &str) -> String {
    format!(
        "({album}.indexed_track_count - CASE WHEN {album}.id IN {marked} THEN \
         (SELECT COUNT(*) FROM local_tracks ht INDEXED BY idx_local_tracks_album_availability \
          WHERE ht.local_album_id = {album}.id AND ht.availability = 'indexed' AND {}) ELSE 0 END)",
        hides_track("ht")
    )
}

/// The songs of the kept credit pair `credit` the person sees, probing
/// `marked` (either [`MARKED_ALBUMS`] or `(SELECT id FROM marked_albums)`).
pub(crate) fn seen_credit_tracks_with(credit: &str, marked: &str) -> String {
    format!(
        "({credit}.indexed_tracks - CASE WHEN {credit}.local_album_id IN {marked} THEN \
         (SELECT COUNT(*) FROM local_tracks ht INDEXED BY idx_local_tracks_album_availability \
          WHERE ht.local_album_id = {credit}.local_album_id AND ht.availability = 'indexed' \
          AND EXISTS (SELECT 1 FROM local_track_artists ha WHERE ha.local_track_id = ht.id \
          AND ha.local_artist_id = {credit}.local_artist_id) AND {}) ELSE 0 END)",
        hides_track("ht")
    )
}

/// What a player read keeps of the tracks `track`: every one, or those the
/// reader's library shows (as ` AND ...`).
pub(crate) fn kept_track(keep: Keep, track: &str) -> String {
    match keep {
        Keep::Everything => String::new(),
        Keep::Mine => ViewRule::Mine.on_track(track),
        Keep::MineSongs => ViewRule::MineSongs.on_track(track),
    }
}

/// What a player read keeps of the albums on column `album_id`: every one,
/// or those the reader's library shows (as ` AND ...`).
pub fn kept_on(keep: Keep, album_id: &str) -> String {
    match keep {
        Keep::Everything => String::new(),
        Keep::Mine | Keep::MineSongs => ViewRule::Mine.on(album_id),
    }
}

/// Every year an album the read keeps has, ascending.
pub fn player_album_years(keep: Keep) -> String {
    format!(
        "SELECT DISTINCT a.year FROM local_albums a WHERE a.year IS NOT NULL AND {}{} \
         ORDER BY a.year",
        owned_album!("a"),
        kept_on(keep, "a.id")
    )
}

/// `ARTIST_SONGS` keeping the tracks `keep` keeps: a narrowed reader's top
/// songs take their copies from their own library.
pub fn artist_songs(keep: Keep) -> String {
    format!(
        "{ARTIST_SONGS_FROM}{}{ARTIST_SONGS_ORDER}",
        kept_track(keep, "t")
    )
}
