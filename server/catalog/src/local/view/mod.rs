//! One person's view of the library: which part of the server's albums a
//! list shows, and the one place that picks how a list reads it.
//!
//! - [`LibraryView`] is what a request asks for, made from its
//!   [`Principal`]: their library, the whole server, what their library
//!   lacks, or (admins) what is in nobody's.
//! - [`Seen`] is the view read inside the list's own snapshot, with the
//!   head of the person's library. A person who sees the whole library and
//!   removed nothing is not narrowed: every list then runs the statements
//!   it would with no view at all. Otherwise [`Seen`] picks the lead
//!   ([`sql::ViewLead`]) that reads the fewest rows, and binds the rule's
//!   values by name.
//!
//! The rule itself lives in `droppedneedle_library::holdings`; nothing
//! here restates it.
//!
//! **Memos.** A total is remembered under the person, their setting and
//! their latest change stamp, beside the catalog revision, which moves
//! whenever an automatic write changes what they see without touching the
//! stamp. Where the albums a view leaves out are the fewer, its totals are
//! everyone's less theirs, so everyone's are counted once for all.

pub(crate) mod albums;
pub(crate) mod apps;
pub(crate) mod artists;
pub(crate) mod kept;
pub(crate) mod marks;
pub(crate) mod playable;
mod reads;
mod songs;
pub use apps::song_places_on_conn;
pub(crate) mod sql;
pub(crate) mod tallies;
pub(crate) mod tracks;

use std::collections::HashMap;

use droppedneedle_auth::{Admin, LibraryMode, LibrarySetting, Principal, Role, RoleRequired};
use droppedneedle_library::holdings;
use rusqlite::types::Value;
use rusqlite::{Connection, Row, Statement};

use self::sql::{
    ArtistTally, RandomPick, ViewLead, ViewPageLead, ViewRule, ViewTally, ViewWalkRule,
};
use super::models::{LibraryPlace, LibraryViewKind};
use super::sql::{CATALOG_REVISION, STATS};
use super::store::{CatalogMemo, LocalCatalog, Tally, count, rows, scalar, unsigned};
use super::stores::StoreError;

/// Which part of the library one request reads, for whom.
#[derive(Debug, Clone)]
pub struct LibraryView {
    pub(crate) kind: LibraryViewKind,
    user_id: String,
    /// They see the whole library.
    pub(crate) whole: bool,
    /// Their asks read as theirs: always, when they see the whole library.
    open: bool,
    /// True when the signed-in caller holds the admin role.
    admin: bool,
}

impl LibraryView {
    /// The part of the library `caller` asks for. Only an admin may ask
    /// for the albums in nobody's library.
    pub fn of(caller: &Principal, kind: LibraryViewKind) -> Result<Self, RoleRequired> {
        if kind == LibraryViewKind::Nobody {
            Admin::try_from(caller.clone())?;
        }
        Ok(Self::asked(caller, kind))
    }

    /// The caller's own library.
    pub fn mine(caller: &Principal) -> Self {
        Self::asked(caller, LibraryViewKind::Mine)
    }

    /// Every album the server holds, marked for the caller.
    pub fn server(caller: &Principal) -> Self {
        Self::asked(caller, LibraryViewKind::Server)
    }

    /// A player app caller's own library, from the account the app
    /// password proved: as [`Self::mine`] reads a signed-in person's.
    pub fn of_app(user_id: &str, role: Role, library: LibrarySetting) -> Self {
        Self {
            kind: LibraryViewKind::Mine,
            user_id: user_id.to_owned(),
            whole: library.mode == LibraryMode::Whole,
            open: library.asks_open(role),
            admin: false,
        }
    }

    pub(crate) fn asked(caller: &Principal, kind: LibraryViewKind) -> Self {
        Self {
            kind,
            user_id: caller.user_id().to_owned(),
            whole: caller.library_mode() == LibraryMode::Whole,
            open: holdings::asks_open(caller),
            admin: Admin::try_from(caller.clone()).is_ok(),
        }
    }

    /// Every album the server holds, marked for nobody: for a reader that
    /// is not any one person's. A caller that answers a person and passes
    /// this shows them albums outside their library.
    pub fn everything() -> Self {
        Self {
            kind: LibraryViewKind::Server,
            user_id: String::new(),
            whole: true,
            open: true,
            admin: false,
        }
    }

    /// Whose view it is.
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// The part asked for.
    pub(crate) fn kind(&self) -> LibraryViewKind {
        self.kind
    }

    /// Whether the request belongs to a signed-in administrator.
    pub(crate) fn is_admin(&self) -> bool {
        self.admin
    }

    /// Whether the caller is a restricted own-library user whose adds require
    /// approval (`LibrarySetting::restricted`).
    pub(crate) fn is_restricted(&self) -> bool {
        !self.whole && !self.open
    }
}

/// How much the server holds, for the estimates: a little old is as good.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Size {
    pub(super) albums: f64,
    pub(super) tracks: f64,
    pub(super) artists: f64,
}

pub(crate) mod internals {
    use super::{LibraryView, Size, ViewRule};

    /// What a list costs to read in its own order.
    #[derive(Debug, Clone, Copy)]
    pub struct Walked {
        /// Rows up to the page's last, from the top or the cursor.
        pub reach: u64,
        /// Whether an index holds the order, so a walk stops at a full page.
        pub indexed: bool,
        /// The share of rows the request's filters keep, 1 with none.
        pub kept: f64,
    }

    /// A view in one snapshot.
    #[derive(Debug, Clone)]
    pub struct Seen {
        pub(super) view: LibraryView,
        pub(super) rule: ViewRule,
        pub(super) size: Option<Size>,
        /// The person's rows a list can start from: an own library's albums,
        /// or the albums a whole library had removed.
        pub(super) rows: f64,
        pub(super) stamp: i64,
        pub(super) empty: bool,
        /// The person does not see every song of the albums their library
        /// shows, so lists and totals of songs test each one.
        pub(super) by_song: bool,
        /// Catalog revision read in the same snapshot, reused by follow-up memos.
        pub(super) revision: Option<i64>,
    }
}

pub(crate) use internals::{Seen, Walked};

impl Walked {
    /// A read of every row, as a total makes.
    pub const WHOLE: Self = Self {
        reach: u64::MAX,
        indexed: false,
        kept: 1.0,
    };
}

/// The share of a list's rows its filters are taken to keep where nothing
/// tells: a broad filter keeps more, which only makes the walk cheaper
/// than expected.
pub(crate) const FILTER_KEEPS: f64 = 0.1;

/// Maximum removed-album count for whole-library Bloom-filter (`NOT IN`) walks
/// and single-statement few-removal offset lookups.
const WHOLE_NOT_IN_MAX: f64 = 500.0;

/// Maximum held-album count for own-library Bloom-filter (`IN`) walks.
const OWN_IN_MAX: f64 = 600.0;

/// Maximum album count for small `Members`/`Removed` sets that skip `STATS`
/// on totals-only reads and materialize directly in `favorite_counts`.
const SMALL_SET_MAX: f64 = 50.0;

impl Seen {
    /// The view that narrows nothing.
    pub fn everything() -> Self {
        Self::everything_at(None)
    }

    /// The view that narrows nothing, carrying the revision read for this request.
    fn everything_at(revision: Option<i64>) -> Self {
        Self {
            view: LibraryView::everything(),
            rule: ViewRule::Everything,
            size: None,
            rows: 0.0,
            stamp: 0,
            empty: false,
            by_song: false,
            revision,
        }
    }

    /// Lightweight view check for reads that only need `rule()` / `is_empty()`
    /// (not `revision` or catalog `size`), skipping `CATALOG_REVISION` and
    /// `STATS`.
    pub(crate) fn rule_in(conn: &Connection, view: &LibraryView) -> rusqlite::Result<Self> {
        Self::resolve(conn, view, None)
    }

    /// Read `view` in `conn`'s snapshot, recalling the person's head and the
    /// catalog size from `memo` at the snapshot's `catalog_revision`.
    pub fn read_in(
        conn: &Connection,
        view: &LibraryView,
        memo: &CatalogMemo,
    ) -> rusqlite::Result<Self> {
        Self::read_in_mode(conn, view, memo, true)
    }

    /// Like [`Self::read_in`] for totals-only endpoints (`genres`,
    /// `album_format_counts`, `decades`, letter indexes, unfiltered track
    /// lists): skips `STATS` when `view.whole` is true or when an own-library
    /// caller holds at most [`SMALL_SET_MAX`] albums, because `Members` always
    /// wins there without checking catalog size.
    pub(crate) fn read_totals_in(
        conn: &Connection,
        view: &LibraryView,
        memo: &CatalogMemo,
    ) -> rusqlite::Result<Self> {
        Self::read_in_mode(conn, view, memo, false)
    }

    fn read_in_mode(
        conn: &Connection,
        view: &LibraryView,
        memo: &CatalogMemo,
        always_size: bool,
    ) -> rusqlite::Result<Self> {
        if view.kind == LibraryViewKind::Server {
            return Ok(Self::everything());
        }
        let revision: i64 = scalar(conn, CATALOG_REVISION.text(), &[])?;
        let mut seen = Self::resolve(conn, view, Some(revision))?;
        if seen.is_everything() {
            return Ok(seen);
        }
        let skip_size = !always_size
            && (seen.rule == ViewRule::Nobody
                || view.whole
                || (seen.rule == ViewRule::Mine && seen.rows <= SMALL_SET_MAX));
        if !skip_size {
            seen.size = Some(read_size_on_conn(conn, memo, revision)?);
        }
        Ok(seen)
    }

    /// Which albums `view` keeps in `conn`'s snapshot, from the person's
    /// head: the one place that decides it, for every reader.
    fn resolve(
        conn: &Connection,
        view: &LibraryView,
        revision: Option<i64>,
    ) -> rusqlite::Result<Self> {
        if view.kind == LibraryViewKind::Server {
            return Ok(Self::everything_at(revision));
        }
        let mut seen = Self {
            view: view.clone(),
            ..Self::everything_at(revision)
        };
        if view.kind == LibraryViewKind::Nobody {
            let any: bool = seen.scalar(conn, sql::ANY_IN_NOBODYS.text(), &[])?;
            seen.rule = ViewRule::Nobody;
            seen.empty = !any;
            return Ok(seen);
        }
        let head = seen.head(conn)?;
        let driving = unsigned(if view.whole {
            head.removed
        } else {
            head.members
        });
        let mine = view.kind == LibraryViewKind::Mine;
        // With no row to go by, a whole library lacks nothing but single
        // songs and an own one holds nothing.
        seen.by_song = head.marks && (view.whole || driving > 0);
        if driving == 0 && !seen.by_song {
            if mine == view.whole {
                return Ok(Self::everything_at(revision));
            }
            seen.empty = true;
        }
        seen.rule = if mine {
            ViewRule::Mine
        } else {
            ViewRule::NotMine
        };
        seen.rows = driving as f64;
        seen.stamp = head.stamp;
        Ok(seen)
    }

    /// The catalog revision this snapshot was read at, if any.
    pub(crate) fn revision(&self) -> Option<i64> {
        self.revision
    }

    /// The person's head in `conn`'s snapshot (zeros when they have no row).
    fn head(&self, conn: &Connection) -> rusqlite::Result<holdings::sql::Head> {
        Ok(self
            .rows(
                conn,
                holdings::sql::HEAD.text(),
                &[],
                holdings::sql::Head::read,
            )?
            .pop()
            .unwrap_or(holdings::sql::Head {
                removed: 0,
                members: 0,
                stamp: 0,
                marks: false,
            }))
    }

    /// The albums the view keeps, as a rule.
    pub(crate) fn rule(&self) -> ViewRule {
        self.rule
    }

    /// Whether the view narrows nothing.
    pub(crate) fn is_everything(&self) -> bool {
        self.rule == ViewRule::Everything
    }

    /// Whether the person sees the whole library, less what they removed.
    pub(crate) fn is_whole(&self) -> bool {
        self.view.whole
    }

    /// Whether the view keeps at least half the server's albums (so over-fetch
    /// and filter reads fewer rows than probing every candidate).
    pub(crate) fn high_share(&self) -> bool {
        self.share() >= 0.5
    }

    fn size_or_default(&self) -> Size {
        self.size.unwrap_or_default()
    }

    /// Server-wide owned album count from the snapshot's cached `STATS`, when loaded.
    pub(crate) fn size_albums(&self) -> Option<u64> {
        self.size.map(|s| s.albums as u64)
    }

    /// Mode-split rule for this view. Uses the few-removal partial-index
    /// `NOT IN` Bloom filter when `prefer_in` is true below [`WHOLE_NOT_IN_MAX`],
    /// and direct correlated `LIMIT 1` PK probes otherwise.
    /// Never the `IN` forms where songs are tested one by one.
    pub(crate) fn walk_rule(&self, prefer_in: bool) -> ViewWalkRule {
        if self.by_song {
            return match (self.rule, self.view.whole) {
                (ViewRule::NotMine, true) => ViewWalkRule::NotMineWholeSongs,
                (ViewRule::NotMine, false) => ViewWalkRule::NotMineOwnSongs,
                (_, true) => ViewWalkRule::WalkWholeSongs,
                (_, false) => ViewWalkRule::WalkOwnSongs,
            };
        }
        self.album_walk_rule(prefer_in)
    }

    /// [`Self::walk_rule`] for a statement that reads albums only.
    fn album_walk_rule(&self, prefer_in: bool) -> ViewWalkRule {
        match self.rule {
            ViewRule::Everything => ViewWalkRule::Everything,
            ViewRule::MineSongs | ViewRule::NotMineSongs => {
                unreachable!("a view's own rule is over albums")
            }
            ViewRule::Mine if prefer_in && self.view.whole && self.rows <= WHOLE_NOT_IN_MAX => {
                ViewWalkRule::WalkWholeNotIn
            }
            ViewRule::Mine if self.view.whole => ViewWalkRule::WalkWhole,
            ViewRule::Mine => ViewWalkRule::WalkOwn,
            ViewRule::NotMine if self.view.whole => ViewWalkRule::NotMineWhole,
            ViewRule::NotMine => ViewWalkRule::NotMineOwn,
            ViewRule::Nobody => ViewWalkRule::Nobody,
        }
    }

    /// Map a [`ViewLead`] to the lean [`ViewPageLead`] specialized for this
    /// person's library mode and set size. Leads song by song have none.
    pub(crate) fn page_lead(&self, lead: ViewLead) -> Option<ViewPageLead> {
        match lead {
            ViewLead::Walk => match self.album_walk_rule(true) {
                ViewWalkRule::WalkWholeNotIn => Some(ViewPageLead::WalkWholeNotIn),
                ViewWalkRule::WalkWhole => Some(ViewPageLead::WalkWhole),
                ViewWalkRule::WalkOwn if self.rows <= OWN_IN_MAX => Some(ViewPageLead::WalkOwnIn),
                ViewWalkRule::WalkOwn => Some(ViewPageLead::WalkOwn),
                _ => None,
            },
            ViewLead::Members => Some(ViewPageLead::Members),
            ViewLead::Rest if !self.view.whole => Some(ViewPageLead::RestOwn),
            ViewLead::Rest => None,
            ViewLead::Removed => Some(ViewPageLead::Removed),
            ViewLead::Everything
            | ViewLead::RestAlbums
            | ViewLead::Nobody
            | ViewLead::WalkSongs
            | ViewLead::MembersSongs
            | ViewLead::RestSongs => None,
        }
    }

    /// Small-set driving lead (`Members` or `Removed`, `<= SMALL_SET_MAX`
    /// albums) for `VIEW_FAVORITE_COUNTS_SMALL`, or `None` when per-favorite
    /// probes win.
    pub(crate) fn favorite_counts_small_lead(&self) -> Option<sql::ViewOffsetLead> {
        if self.rows > SMALL_SET_MAX || self.by_song {
            return None;
        }
        if self.rule == ViewRule::Mine && !self.view.whole {
            Some(sql::ViewOffsetLead::Members)
        } else if self.rule == ViewRule::NotMine && self.view.whole {
            Some(sql::ViewOffsetLead::Removed)
        } else {
            None
        }
    }

    /// Whether this view is a whole-library person with at most
    /// [`WHOLE_NOT_IN_MAX`] removed albums, eligible for single-statement
    /// few-removal offset lookups and in-memory hidden-id checks.
    pub(crate) fn is_few_removed(&self) -> bool {
        self.rule == ViewRule::Mine && self.view.whole && self.rows <= WHOLE_NOT_IN_MAX
    }

    /// The share of the server's tracks that `tracks` of them are.
    pub(crate) fn share_of_tracks(&self, tracks: u64) -> f64 {
        (tracks as f64 / self.size_or_default().tracks.max(1.0)).min(1.0)
    }

    /// About how many tracks the view holds.
    pub(crate) fn about_tracks(&self) -> u64 {
        (self.size_or_default().tracks * self.share()) as u64
    }

    /// How to pick one decade's random tracks from the person's driving rows
    /// (`MembersOfYears` for own `Mine`, `RemovedOfYears` for whole `NotMine`),
    /// or none when the year index reads fewer rows.
    pub(crate) fn era_pick(&self) -> Option<RandomPick> {
        let decade = self.size_or_default().tracks * 0.25;
        if self.rows * self.per_album() >= decade {
            return None;
        }
        if self.by_song {
            return (self.rule == ViewRule::Mine && !self.view.whole)
                .then_some(RandomPick::MembersSongsOfYears);
        }
        if self.rule == ViewRule::Mine && !self.view.whole {
            Some(RandomPick::MembersOfYears)
        } else if self.rule == ViewRule::NotMine && self.view.whole {
            Some(RandomPick::RemovedOfYears)
        } else {
            None
        }
    }

    /// How to pick among all the person's tracks at random, or none where
    /// they see most of the server: drawing from all of it and keeping what
    /// is theirs then reads fewer rows.
    pub(crate) fn sampled_pick(&self) -> Option<RandomPick> {
        if self.share() >= 0.5 {
            return None;
        }
        if self.by_song {
            return (self.rule == ViewRule::Mine && !self.view.whole)
                .then_some(RandomPick::MembersSongs);
        }
        if self.rule == ViewRule::Mine && !self.view.whole {
            Some(RandomPick::Members)
        } else if self.rule == ViewRule::NotMine && self.view.whole {
            Some(RandomPick::Removed)
        } else {
            None
        }
    }

    /// Whether the view holds no album at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.empty
    }

    /// Whether the person's rows are the albums the view keeps, not the
    /// ones it leaves out.
    fn rows_are_kept(&self) -> bool {
        (self.rule == ViewRule::Mine) != self.view.whole
    }

    /// The share of the server's albums the view keeps.
    pub(crate) fn share(&self) -> f64 {
        let rows = (self.rows / self.size_or_default().albums.max(1.0)).min(1.0);
        if self.rows_are_kept() {
            rows
        } else {
            1.0 - rows
        }
    }

    /// Tracks on an album, on average.
    fn per_album(&self) -> f64 {
        let size = self.size_or_default();
        (size.tracks / size.albums.max(1.0)).max(1.0)
    }

    /// The lead that reads the fewest rows for a page of albums, and that
    /// many. When `covered` is true (the sort index holds `a.id`, as for
    /// `Year` and `DateAdded`) and the filter keeps most rows, a walk checks
    /// `a.id` on the index before touching table rows, avoiding the random PK
    /// lookups and temp sort of `Members`.
    pub(crate) fn album_page(&self, walked: Walked, covered: bool) -> (ViewLead, f64) {
        let weight = if walked.indexed && covered && walked.kept >= 0.5 {
            0.35
        } else {
            1.0
        };
        self.page(walked, self.size_or_default().albums, 1.0, weight)
    }

    /// [`Seen::album_page`] for a page of tracks. `covered` says the
    /// order's index holds the album id: one without it reads each track's
    /// row to test the view.
    pub fn track_page(&self, walked: Walked, covered: bool) -> (ViewLead, f64) {
        let weight = if covered { 1.0 } else { 2.0 };
        let (lead, cost) = self.page(
            walked,
            self.size_or_default().tracks,
            self.per_album(),
            weight,
        );
        (self.over_songs(lead), cost)
    }

    /// The cost pick. Walking the order reads rows until the page is full:
    /// its reach over the share the view and the filters keep, or every
    /// row with no index to stop on. Starting from albums reads all their
    /// rows and sorts them, taken as twice the reading.
    fn page(&self, walked: Walked, all: f64, per_album: f64, weight: f64) -> (ViewLead, f64) {
        let size = self.size_or_default();
        let walk = if walked.indexed {
            (walked.reach as f64 / (self.share() * walked.kept).max(f64::EPSILON)).min(all)
        } else {
            all
        } * weight;
        let from_rows = self.rows * per_album * 2.0;
        let cheaper = |lead, cost: f64, walk_lead| {
            if cost < walk {
                (lead, cost)
            } else {
                (walk_lead, walk)
            }
        };
        match self.rule {
            ViewRule::Everything => (ViewLead::Everything, walk),
            ViewRule::MineSongs | ViewRule::NotMineSongs => {
                unreachable!("a view's own rule is over albums")
            }
            ViewRule::Nobody => (ViewLead::Nobody, size.albums),
            ViewRule::Mine if self.view.whole => (ViewLead::Walk, walk),
            ViewRule::Mine if self.size.is_none() => (ViewLead::Members, from_rows),
            ViewRule::Mine => cheaper(ViewLead::Members, from_rows, ViewLead::Walk),
            ViewRule::NotMine if self.view.whole => (ViewLead::Removed, from_rows),
            ViewRule::NotMine => {
                let rest = (size.albums - self.rows).max(0.0);
                let from_albums = size.albums + rest * per_album * 2.0;
                cheaper(ViewLead::RestAlbums, from_albums, ViewLead::Rest)
            }
        }
    }

    /// How a total is counted: over some albums, or with `true` as
    /// everyone's less theirs, whichever reads fewer albums.
    pub fn totals(&self) -> (ViewTally, bool) {
        let few = self
            .size
            .map_or(self.rows <= SMALL_SET_MAX, |s| self.rows * 2.0 <= s.albums);
        match self.rule {
            ViewRule::Everything => (ViewTally::Everything, false),
            ViewRule::MineSongs | ViewRule::NotMineSongs => {
                unreachable!("a view's own rule is over albums")
            }
            ViewRule::Nobody => (ViewTally::Nobody, false),
            ViewRule::Mine if self.view.whole => (ViewTally::Removed, true),
            ViewRule::NotMine if self.view.whole => (ViewTally::Removed, false),
            ViewRule::Mine if few => (ViewTally::Members, false),
            ViewRule::NotMine if few => (ViewTally::Members, true),
            ViewRule::Mine => (ViewTally::RestAlbums, true),
            ViewRule::NotMine => (ViewTally::RestAlbums, false),
        }
    }

    /// The artists of the view, counted as [`Seen::song_totals`].
    pub(crate) fn artists(&self) -> ArtistTally {
        let (lead, less) = self.song_totals();
        ArtistTally::of(lead, less)
    }

    /// Whether a page of artists by name is cheaper read in name order,
    /// testing each, than from [`Seen::artists`]'s counts: those read each
    /// counted album three times over (plus every kept artist when subtracting
    /// a complement), while a walk stops once `reach` artists pass.
    pub(crate) fn artists_by_name(&self, reach: u64) -> bool {
        let size = self.size_or_default();
        let (tally, less) = self.totals();
        let base = match tally {
            ViewTally::Nobody => return false,
            ViewTally::RestAlbums => size.albums * 2.0 - self.rows,
            _ => self.rows * 3.0,
        };
        let counted = if less { base + size.artists } else { base };
        let per_artist = (size.albums / size.artists.max(1.0)).max(1.0);
        let artist_share = 1.0 - (1.0 - self.share()).powf(per_artist);
        let walk = (reach as f64 / artist_share.max(f64::EPSILON)).min(size.artists);
        !self.is_everything() && walk < counted
    }

    /// [`Self::song_total`] for a total of albums.
    pub(crate) fn total<F>(&self, conn: &Connection, count: F) -> rusqlite::Result<u64>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<u64>,
    {
        self.total_of(conn, self.totals(), count)
    }

    fn total_of<F>(
        &self,
        conn: &Connection,
        (tally, less): (ViewTally, bool),
        count: F,
    ) -> rusqlite::Result<u64>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<u64>,
    {
        let counted = count(conn, self, tally.lead())?;
        if less {
            Ok(count(conn, self, ViewLead::Everything)?.saturating_sub(counted))
        } else {
            Ok(counted)
        }
    }

    /// Totals of albums over the view inside an already-open WAL snapshot,
    /// recalling from `memo` or computing and storing on `conn` in one
    /// pooled read.
    pub(crate) fn totals_on_conn<F>(
        &self,
        conn: &Connection,
        memo: &CatalogMemo,
        key: &str,
        personal: bool,
        count: F,
    ) -> rusqlite::Result<Vec<u64>>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<Vec<u64>>,
    {
        self.totals_of(conn, memo, key, personal, self.totals(), None, count)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn totals_of<F>(
        &self,
        conn: &Connection,
        memo: &CatalogMemo,
        key: &str,
        personal: bool,
        (tally, less): (ViewTally, bool),
        expected_sound: Option<u64>,
        count: F,
    ) -> rusqlite::Result<Vec<u64>>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<Vec<u64>>,
    {
        let revision = match self.revision {
            Some(rev) => rev,
            None => scalar(conn, CATALOG_REVISION.text(), &[])?,
        };
        let sound_fresh = || expected_sound.is_none_or(|rev| memo.sound_revision() == Some(rev));
        let recall_or = |lead: ViewLead| -> rusqlite::Result<Vec<u64>> {
            let remembered = self
                .remembered_as(lead.rule(), key)
                .filter(|_| !personal && sound_fresh());
            if let Some(ref k) = remembered
                && let Some(cached) = memo.recall_counted(revision, k)
            {
                return Ok(cached);
            }
            let value = count(conn, self, lead)?;
            if let Some(k) = remembered {
                memo.keep_counted_if_sound(revision, k, value.clone(), expected_sound);
            }
            Ok(value)
        };
        let counted = recall_or(tally.lead())?;
        if !less {
            return Ok(counted);
        }
        let all = recall_or(ViewLead::Everything)?;
        Ok(all
            .into_iter()
            .zip(counted)
            .map(|(all, left_out)| all.saturating_sub(left_out))
            .collect())
    }

    /// Totals of the view's artists inside an already-open WAL snapshot,
    /// recalling from `memo` or computing and storing on `conn`.
    pub(crate) fn artist_totals_on_conn<F>(
        &self,
        conn: &Connection,
        memo: &CatalogMemo,
        key: &str,
        personal: bool,
        count: F,
    ) -> rusqlite::Result<Vec<u64>>
    where
        F: FnOnce(&Connection, &Self) -> rusqlite::Result<Vec<u64>>,
    {
        let remembered = self.remembered_as(self.rule, key).filter(|_| !personal);
        let revision = if remembered.is_some() {
            match self.revision {
                Some(rev) => Some(rev),
                None => Some(scalar(conn, CATALOG_REVISION.text(), &[])?),
            }
        } else {
            None
        };
        if let (Some(rev), Some(k)) = (revision, &remembered)
            && let Some(cached) = memo.recall_counted(rev, k)
        {
            return Ok(cached);
        }
        let value = count(conn, self)?;
        if let (Some(rev), Some(k)) = (revision, remembered) {
            memo.keep_counted(rev, k, value.clone());
        }
        Ok(value)
    }

    /// Named tallies over the view inside an already-open WAL snapshot,
    /// recalling from `memo` or computing and storing on `conn` in one read:
    /// of albums by [`Seen::totals`], of songs by [`Seen::song_totals`].
    pub(crate) fn tallies_on_conn(
        &self,
        conn: &Connection,
        memo: &CatalogMemo,
        (tally, less): (ViewTally, bool),
        name: &'static str,
        statement: fn(ViewTally) -> String,
        map: fn(&Row<'_>) -> rusqlite::Result<Tally>,
    ) -> rusqlite::Result<Vec<Tally>> {
        if self.is_empty() {
            return Ok(Vec::new());
        }
        let revision = match self.revision {
            Some(rev) => rev,
            None => scalar(conn, CATALOG_REVISION.text(), &[])?,
        };
        let recall_or = |tally: ViewTally| -> rusqlite::Result<Vec<Tally>> {
            let remembered = self.remembered_as(tally.lead().rule(), name);
            if let Some(ref k) = remembered
                && let Some(cached) = memo.recall_tallies(revision, k)
            {
                return Ok(cached);
            }
            let text = statement(tally);
            let value = if tally == ViewTally::Everything {
                rows(conn, &text, &[], map)?
            } else {
                self.rows(conn, &text, &[], map)?
            };
            if let Some(k) = remembered {
                memo.keep_tallies(revision, k, value.clone());
            }
            Ok(value)
        };
        let counted = recall_or(tally)?;
        if !less {
            return Ok(counted);
        }
        Ok(subtract_tallies(recall_or(ViewTally::Everything)?, counted))
    }

    /// The key a total over `rule`'s albums is remembered under, or none
    /// where it cannot be: what is in nobody's library moves with every
    /// account. Everyone's totals keep `key` as it is.
    pub(crate) fn remembered_as(&self, rule: ViewRule, key: &str) -> Option<String> {
        match rule {
            ViewRule::Everything => Some(key.to_owned()),
            ViewRule::Nobody => None,
            ViewRule::Mine | ViewRule::NotMine | ViewRule::MineSongs | ViewRule::NotMineSongs => {
                Some(format!("{} {rule:?} {key}", self.generation(self.stamp)))
            }
        }
    }

    /// What a person's memo keys start with at `stamp`: a later stamp or
    /// another setting starts a new generation, and the memo drops the
    /// older ones.
    fn generation(&self, stamp: i64) -> String {
        let LibraryView {
            user_id,
            whole,
            open,
            ..
        } = &self.view;
        format!("u:{user_id}:{stamp}:{whole}:{open}")
    }

    /// Bind the rule's values by name and `values` to every other
    /// parameter in order, so a statement takes the view wherever its text
    /// puts it.
    pub(crate) fn bind(
        &self,
        statement: &mut Statement<'_>,
        values: &[Value],
    ) -> rusqlite::Result<()> {
        let mut rest = values.iter();
        for at in 1..=statement.parameter_count() {
            match statement.parameter_name(at) {
                Some(":view_user") => {
                    statement.raw_bind_parameter(at, self.view.user_id.as_str())?
                }
                Some(":view_whole") => {
                    statement.raw_bind_parameter(at, i64::from(self.view.whole))?
                }
                Some(":view_open") => {
                    statement.raw_bind_parameter(at, i64::from(self.view.open))?
                }
                _ => statement.raw_bind_parameter(
                    at,
                    rest.next()
                        .ok_or(rusqlite::Error::InvalidParameterCount(values.len(), at))?,
                )?,
            }
        }
        match rest.len() {
            0 => Ok(()),
            over => Err(rusqlite::Error::InvalidParameterCount(
                values.len(),
                values.len() - over,
            )),
        }
    }

    /// Every row of `text` over `values`, mapped.
    pub fn rows<T>(
        &self,
        conn: &Connection,
        text: &str,
        values: &[Value],
        mut map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>> {
        let mut statement = conn.prepare_cached(text)?;
        self.bind(&mut statement, values)?;
        let mut found = statement.raw_query();
        let mut rows = Vec::new();
        while let Some(row) = found.next()? {
            rows.push(map(row)?);
        }
        Ok(rows)
    }

    /// The first column of the one row `text` answers over `values`.
    pub fn scalar<T: rusqlite::types::FromSql>(
        &self,
        conn: &Connection,
        text: &str,
        values: &[Value],
    ) -> rusqlite::Result<T> {
        self.rows(conn, text, values, |row| row.get(0))?
            .pop()
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }
}

/// Recall or read how much the server holds at `revision`, once per revision.
pub(super) fn read_size_on_conn(
    conn: &Connection,
    memo: &CatalogMemo,
    revision: i64,
) -> rusqlite::Result<Size> {
    let counted = match memo.recall_counted(revision, "library.size") {
        Some(counted) => counted,
        None => {
            let counted: Vec<u64> = conn.prepare_cached(STATS.text())?.query_row([], |row| {
                (0..3)
                    .map(|at| row.get::<_, i64>(at).map(unsigned))
                    .collect()
            })?;
            memo.keep_counted(revision, "library.size".to_owned(), counted.clone());
            counted
        }
    };
    Ok(match counted.as_slice() {
        [albums, artists, tracks] => Size {
            albums: *albums as f64,
            artists: *artists as f64,
            tracks: *tracks as f64,
        },
        _ => Size::default(),
    })
}

impl LocalCatalog {
    /// Where each of `albums`, all on the server, stands for the person.
    /// An album is left out only when its id is empty.
    pub(crate) async fn album_places(
        &self,
        view: &LibraryView,
        albums: impl IntoIterator<Item = &str>,
    ) -> Result<HashMap<String, LibraryPlace>, StoreError> {
        let mut ids: Vec<String> = albums.into_iter().map(str::to_owned).collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        // Whole-library accounts that have removed nothing see every album on
        // the server as theirs (including any open asks); empty user_id is
        // `LibraryView::everything()`.
        if view.whole && view.user_id.is_empty() {
            return Ok(ids
                .into_iter()
                .map(|id| (id, LibraryPlace::Yours))
                .collect());
        }
        let view = view.clone();
        self.read("library.view.places", move |conn| {
            album_places_on_conn(conn, &view, &ids)
        })
        .await
    }
}

/// Where each of `ids` (sorted, deduplicated) stands for `view` inside an
/// already-open WAL snapshot.
pub fn album_places_on_conn(
    conn: &Connection,
    view: &LibraryView,
    ids: &[String],
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    if view.whole && view.user_id.is_empty() {
        return Ok(ids
            .iter()
            .map(|id| (id.clone(), LibraryPlace::Yours))
            .collect());
    }
    let asked = Seen {
        view: view.clone(),
        ..Seen::everything()
    };
    if view.whole && asked.head(conn)?.removed == 0 {
        return Ok(ids
            .iter()
            .map(|id| (id.clone(), LibraryPlace::Yours))
            .collect());
    }
    let list = serde_json::to_string(ids).map_err(|error| {
        rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(error.to_string())))
    })?;
    album_places_raw(conn, &asked, &list)
}

/// Where the album of each of `albums` (`None` for an entry with no
/// library file) stands for `view`, in order, inside an open snapshot, by
/// [`album_places_on_conn`]'s reads: a whole library looks at its head
/// once, and only a view that narrows reads the distinct albums. A view
/// that narrows nothing builds no list.
pub(crate) fn places_in_order(
    conn: &Connection,
    view: &LibraryView,
    albums: &[Option<&str>],
) -> rusqlite::Result<Vec<LibraryPlace>> {
    let asked = Seen {
        view: view.clone(),
        ..Seen::everything()
    };
    let everything = view.whole && (view.user_id.is_empty() || asked.head(conn)?.removed == 0);
    if everything {
        return Ok(albums
            .iter()
            .map(|album| match album {
                Some(_) => LibraryPlace::Yours,
                None => LibraryPlace::NotHeld,
            })
            .collect());
    }
    let mut ids: Vec<&str> = albums.iter().flatten().copied().collect();
    ids.sort_unstable();
    ids.dedup();
    let places = if ids.is_empty() {
        HashMap::new()
    } else {
        let list = serde_json::to_string(&ids)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        album_places_raw(conn, &asked, &list)?
    };
    Ok(albums
        .iter()
        .map(|album| {
            album
                .and_then(|id| places.get(id).copied())
                .unwrap_or(LibraryPlace::NotHeld)
        })
        .collect())
}

/// Run [`sql::ALBUM_PLACES`] directly for a caller whose [`Seen`] already
/// checked `HEAD`, avoiding redundant head lookups per decade or batch.
pub(crate) fn album_places_known_on_conn(
    conn: &Connection,
    seen: &Seen,
    ids: &[String],
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    if seen.is_everything() {
        return Ok(ids
            .iter()
            .map(|id| (id.clone(), LibraryPlace::Yours))
            .collect());
    }
    let list = serde_json::to_string(ids).map_err(|error| {
        rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::other(error.to_string())))
    })?;
    album_places_raw(conn, seen, &list)
}

fn album_places_raw(
    conn: &Connection,
    seen: &Seen,
    list: &str,
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    seen.rows(
        conn,
        sql::ALBUM_PLACES.text(),
        &[Value::Text(list.to_owned())],
        |row| {
            let row = sql::AlbumPlaceRow::read(row)?;
            let place = match (row.seen, row.asked) {
                (true, _) => LibraryPlace::Yours,
                (false, true) => LibraryPlace::Waiting,
                (false, false) => LibraryPlace::OnServer,
            };
            Ok((row.album_id, place))
        },
    )
    .map(|places| places.into_iter().collect())
}

/// Recall or compute a catalog-wide memoized total vector inside an already-open
/// WAL snapshot (no second pooled read).
pub(crate) fn cached_counted_on_conn<F>(
    conn: &Connection,
    memo: &CatalogMemo,
    revision: Option<i64>,
    key: String,
    personal: bool,
    count: F,
) -> rusqlite::Result<Vec<u64>>
where
    F: FnOnce(&Connection) -> rusqlite::Result<Vec<u64>>,
{
    if personal {
        return count(conn);
    }
    let rev = match revision {
        Some(rev) => rev,
        None => scalar(conn, CATALOG_REVISION.text(), &[])?,
    };
    if let Some(cached) = memo.recall_counted(rev, &key) {
        return Ok(cached);
    }
    let value = count(conn)?;
    memo.keep_counted(rev, key, value.clone());
    Ok(value)
}

/// Subtract `counted` (left-out tallies) from `all`, dropping empty buckets
/// and keeping descending-first, ascending-name order.
pub(super) fn subtract_tallies(all: Vec<Tally>, counted: Vec<Tally>) -> Vec<Tally> {
    if counted.is_empty() {
        return all;
    }
    let mut kept: Vec<Tally> = if counted.len() <= 8 {
        all.into_iter()
            .filter_map(|mut tally| {
                if let Some(out) = counted.iter().find(|out| out.key == tally.key) {
                    tally.first = tally.first.saturating_sub(out.first);
                    tally.second = tally.second.saturating_sub(out.second);
                }
                (tally.first > 0).then_some(tally)
            })
            .collect()
    } else {
        let mut left_out: HashMap<String, Tally> = counted
            .into_iter()
            .map(|tally| (tally.key.clone(), tally))
            .collect();
        all.into_iter()
            .filter_map(|mut tally| {
                if let Some(out) = left_out.remove(&tally.key) {
                    tally.first = tally.first.saturating_sub(out.first);
                    tally.second = tally.second.saturating_sub(out.second);
                }
                (tally.first > 0).then_some(tally)
            })
            .collect()
    };
    kept.sort_by(|a, b| b.first.cmp(&a.first).then_with(|| a.name.cmp(&b.name)));
    kept
}

/// A page bound for a statement that counts every row.
pub(crate) fn every_row() -> Value {
    Value::Integer(-1)
}

/// The one row past a page's limit that says another follows.
pub(crate) fn one_past(limit: u64) -> Value {
    count(limit.saturating_add(1))
}
