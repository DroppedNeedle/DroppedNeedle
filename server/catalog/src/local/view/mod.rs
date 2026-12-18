//! One person's view of the library: which part of the server's albums a
//! list shows, and the one place that picks how a list reads it.
//!
//! - [`LibraryView`] is what a request asks for, made from its
//!   [`Principal`]: their library, the whole server, what their library
//!   lacks, or (admins) what is in nobody's.
//! - [`ViewScope`] says whether that narrows anything. A person who sees
//!   the whole library and removed nothing is not narrowed: every list
//!   then runs the statements it would with no view at all.
//! - [`Seen`] is the view read inside the list's own snapshot, with the
//!   head of the person's library. It picks the lead ([`sql::ViewLead`])
//!   that reads the fewest rows, and binds the rule's values by name.
//!
//! The rule itself lives in `droppedneedle_library::holdings`; nothing
//! here restates it.
//!
//! **Memos.** A total is remembered under the person, their setting and
//! their latest change stamp, beside the catalog revision, which moves
//! whenever an automatic write changes what they see without touching the
//! stamp. Where the albums a view leaves out are the fewer, its totals are
//! everyone's less theirs, so everyone's are counted once for all.

pub(crate) mod marks;
mod reads;
pub(crate) mod sql;

use std::collections::HashMap;

use droppedneedle_auth::{Admin, LibraryMode, Principal, RoleRequired};
use droppedneedle_library::holdings;
use rusqlite::types::Value;
use rusqlite::{Connection, Row, Statement};

use self::sql::{ArtistTally, RandomPick, ViewLead, ViewRule, ViewTally};
use super::models::{LibraryPlace, LibraryViewKind};
use super::sql::{CATALOG_REVISION, STATS};
use super::store::{CatalogMemo, LocalCatalog, Tally, count, scalar, unsigned};
use super::stores::StoreError;

/// Which part of the library one request reads, for whom.
#[derive(Debug, Clone)]
pub struct LibraryView {
    kind: LibraryViewKind,
    user_id: String,
    /// They see the whole library.
    whole: bool,
    /// Their asks read as theirs.
    open: bool,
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

    fn asked(caller: &Principal, kind: LibraryViewKind) -> Self {
        let whole = caller.library_mode() == LibraryMode::Whole;
        Self {
            kind,
            user_id: caller.user_id().to_owned(),
            whole,
            open: whole || !caller.adds_wait(),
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
}

/// How much the server holds, for the estimates: a little old is as good.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Size {
    albums: f64,
    tracks: f64,
    artists: f64,
}

/// Whether a request's view narrows its lists.
#[derive(Debug, Clone)]
pub(crate) enum ViewScope {
    /// It does not: every list is the one with no view. Carries the catalog
    /// revision when the head check already read it.
    Everything(Option<i64>),
    /// It does: each list reads the person's head beside its rows via the
    /// shared memo, or reuses the `Seen` already read during scope detection.
    Narrowed(LibraryView, CatalogMemo, Option<Seen>),
}

impl ViewScope {
    /// Whether the view narrows the lists.
    pub(crate) fn narrows(&self) -> bool {
        matches!(self, Self::Narrowed(..))
    }

    /// The catalog revision already read when resolving this scope, if any.
    pub(crate) fn revision(&self) -> Option<i64> {
        match self {
            Self::Everything(revision) => *revision,
            Self::Narrowed(_, _, seen) => seen.as_ref().and_then(Seen::revision),
        }
    }

    /// The view as `conn`'s snapshot has it. Read in the closure of the
    /// list it serves: the lead it picks and the key its totals are kept
    /// under must be those of the rows the list reads.
    pub(crate) fn seen(&self, conn: &Connection) -> rusqlite::Result<Seen> {
        match self {
            Self::Everything(revision) => Ok(Seen::everything_at(*revision)),
            Self::Narrowed(view, memo, _) => Seen::read_in(conn, view, memo),
        }
    }
}

/// What a list costs to read in its own order.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Walked {
    /// Rows up to the page's last, from the top or the cursor.
    pub(crate) reach: u64,
    /// Whether an index holds the order, so a walk stops at a full page.
    pub(crate) indexed: bool,
    /// The share of rows the request's filters keep, 1 with none.
    pub(crate) kept: f64,
}

impl Walked {
    /// A read of every row, as a total makes.
    pub(crate) const WHOLE: Self = Self {
        reach: u64::MAX,
        indexed: false,
        kept: 1.0,
    };
}

/// The share of a list's rows its filters are taken to keep where nothing
/// tells: a broad filter keeps more, which only makes the walk cheaper
/// than expected.
pub(crate) const FILTER_KEEPS: f64 = 0.1;

/// A view in one snapshot.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    view: LibraryView,
    rule: ViewRule,
    size: Size,
    /// The person's rows a list can start from: an own library's albums,
    /// or the albums a whole library had removed.
    rows: f64,
    stamp: i64,
    empty: bool,
    /// Catalog revision read in the same snapshot, reused by follow-up memos.
    revision: Option<i64>,
}

impl Seen {
    /// The view that narrows nothing.
    pub(crate) fn everything() -> Self {
        Self::everything_at(None)
    }

    /// The view that narrows nothing, carrying the revision read for this request.
    fn everything_at(revision: Option<i64>) -> Self {
        Self {
            view: LibraryView::everything(),
            rule: ViewRule::Everything,
            size: Size::default(),
            rows: 0.0,
            stamp: 0,
            empty: false,
            revision,
        }
    }

    /// Read `view` in `conn`'s snapshot, recalling the person's head and the
    /// catalog size from `memo` at the snapshot's `catalog_revision`.
    fn read_in(
        conn: &Connection,
        view: &LibraryView,
        memo: &CatalogMemo,
    ) -> rusqlite::Result<Self> {
        if view.kind == LibraryViewKind::Server {
            return Ok(Self::everything());
        }
        let revision: i64 = scalar(conn, CATALOG_REVISION.text(), &[])?;
        let mut seen = Self {
            view: view.clone(),
            revision: Some(revision),
            ..Self::everything()
        };
        if view.kind == LibraryViewKind::Nobody {
            let any: bool = seen.scalar(conn, sql::ANY_IN_NOBODYS.text(), &[])?;
            seen.rule = ViewRule::Nobody;
            seen.empty = !any;
            seen.size = read_size_on_conn(conn, memo, revision)?;
            return Ok(seen);
        }
        let head = seen.head(conn)?;
        let (removed, members, stamp) =
            (unsigned(head.removed), unsigned(head.members), head.stamp);
        let driving = if view.whole { removed } else { members };
        let mine = view.kind == LibraryViewKind::Mine;
        // With no row to go by, a whole library lacks nothing and an own
        // one holds nothing.
        if driving == 0 {
            if mine == view.whole {
                return Ok(Self::everything_at(Some(revision)));
            }
            seen.empty = true;
        }
        seen.size = read_size_on_conn(conn, memo, revision)?;
        seen.rule = if mine {
            ViewRule::Mine
        } else {
            ViewRule::NotMine
        };
        seen.rows = driving as f64;
        seen.stamp = stamp;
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

    /// The share of the server's tracks that `tracks` of them are.
    pub(crate) fn share_of_tracks(&self, tracks: u64) -> f64 {
        (tracks as f64 / self.size.tracks.max(1.0)).min(1.0)
    }

    /// About how many tracks the view holds.
    pub(crate) fn about_tracks(&self) -> u64 {
        (self.size.tracks * self.share()) as u64
    }

    /// How to pick among one decade's tracks at random: from the year's
    /// index, or from the person's own albums where those hold fewer.
    pub(crate) fn era_pick(&self) -> RandomPick {
        let decade = self.size.tracks * FILTER_KEEPS;
        if self.rows_are_kept() && self.rows * self.per_album() < decade {
            RandomPick::MembersOfYears
        } else {
            RandomPick::Years
        }
    }

    /// How to pick among all the person's tracks at random, or none where
    /// they see most of the server: drawing from all of it and keeping what
    /// is theirs then reads fewer rows.
    pub(crate) fn sampled_pick(&self) -> Option<RandomPick> {
        (self.rows_are_kept() && self.share() < 0.5).then_some(RandomPick::Members)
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
    fn share(&self) -> f64 {
        let rows = (self.rows / self.size.albums.max(1.0)).min(1.0);
        if self.rows_are_kept() {
            rows
        } else {
            1.0 - rows
        }
    }

    /// Tracks on an album, on average.
    fn per_album(&self) -> f64 {
        (self.size.tracks / self.size.albums.max(1.0)).max(1.0)
    }

    /// The lead that reads the fewest rows for a page of albums, and that
    /// many.
    pub(crate) fn album_page(&self, walked: Walked) -> (ViewLead, f64) {
        self.page(walked, self.size.albums, 1.0, 1.0)
    }

    /// [`Seen::album_page`] for a page of tracks. `covered` says the
    /// order's index holds the album id: one without it reads each track's
    /// row to test the view.
    pub(crate) fn track_page(&self, walked: Walked, covered: bool) -> (ViewLead, f64) {
        let weight = if covered { 1.0 } else { 2.0 };
        self.page(walked, self.size.tracks, self.per_album(), weight)
    }

    /// The cost pick. Walking the order reads rows until the page is full:
    /// its reach over the share the view and the filters keep, or every
    /// row with no index to stop on. Starting from albums reads all their
    /// rows and sorts them, taken as twice the reading.
    fn page(&self, walked: Walked, all: f64, per_album: f64, weight: f64) -> (ViewLead, f64) {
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
            ViewRule::Nobody => (ViewLead::Nobody, self.size.albums),
            ViewRule::Mine if self.view.whole => (ViewLead::Walk, walk),
            ViewRule::Mine => cheaper(ViewLead::Members, from_rows, ViewLead::Walk),
            ViewRule::NotMine if self.view.whole => (ViewLead::Removed, from_rows),
            ViewRule::NotMine => {
                let rest = (self.size.albums - self.rows).max(0.0);
                let from_albums = self.size.albums + rest * per_album * 2.0;
                cheaper(ViewLead::RestAlbums, from_albums, ViewLead::Rest)
            }
        }
    }

    /// How a total is counted: over some albums, or with `true` as
    /// everyone's less theirs, whichever reads fewer albums.
    pub(crate) fn totals(&self) -> (ViewTally, bool) {
        let few = self.rows * 2.0 <= self.size.albums;
        match self.rule {
            ViewRule::Everything => (ViewTally::Everything, false),
            ViewRule::Nobody => (ViewTally::Nobody, false),
            ViewRule::Mine if self.view.whole => (ViewTally::Removed, true),
            ViewRule::NotMine if self.view.whole => (ViewTally::Removed, false),
            ViewRule::Mine if few => (ViewTally::Members, false),
            ViewRule::NotMine if few => (ViewTally::Members, true),
            ViewRule::Mine => (ViewTally::RestAlbums, true),
            ViewRule::NotMine => (ViewTally::RestAlbums, false),
        }
    }

    /// The artists of the view, counted as [`Seen::totals`].
    pub(crate) fn artists(&self) -> ArtistTally {
        let (lead, less) = self.totals();
        ArtistTally::of(lead, less)
    }

    /// Whether a page of artists by name is cheaper read in name order,
    /// testing each, than from [`Seen::artists`]'s counts: those read each
    /// counted album three times over (plus every kept artist when subtracting
    /// a complement), while a walk stops once `reach` artists pass.
    pub(crate) fn artists_by_name(&self, reach: u64) -> bool {
        let (tally, less) = self.totals();
        let base = match tally {
            ViewTally::Nobody => return false,
            ViewTally::RestAlbums => self.size.albums * 2.0 - self.rows,
            _ => self.rows * 3.0,
        };
        let counted = if less { base + self.size.artists } else { base };
        let per_artist = (self.size.albums / self.size.artists.max(1.0)).max(1.0);
        let artist_share = 1.0 - (1.0 - self.share()).powf(per_artist);
        let walk = (reach as f64 / artist_share.max(f64::EPSILON)).min(self.size.artists);
        !self.is_everything() && walk < counted
    }

    /// Run `count` for the view's total over `conn`: once, or for everyone
    /// and for the albums the view leaves out.
    pub(crate) fn total<F>(&self, conn: &Connection, count: F) -> rusqlite::Result<u64>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<u64>,
    {
        let (tally, less) = self.totals();
        let counted = count(conn, self, tally.lead())?;
        if less {
            Ok(count(conn, self, ViewLead::Everything)?.saturating_sub(counted))
        } else {
            Ok(counted)
        }
    }

    /// Totals over the view inside an already-open WAL snapshot, recalling
    /// from `memo` or computing and storing on `conn` in one pooled read.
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
        let revision = match self.revision {
            Some(rev) => rev,
            None => scalar(conn, CATALOG_REVISION.text(), &[])?,
        };
        let recall_or = |lead: ViewLead| -> rusqlite::Result<Vec<u64>> {
            let remembered = self.remembered_as(lead.rule(), key).filter(|_| !personal);
            if let Some(ref k) = remembered
                && let Some(cached) = memo.recall_counted(revision, k)
            {
                return Ok(cached);
            }
            let value = count(conn, self, lead)?;
            if let Some(k) = remembered {
                memo.keep_counted(revision, k, value.clone());
            }
            Ok(value)
        };
        let (tally, less) = self.totals();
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

    /// Named tallies over the view inside an already-open WAL snapshot,
    /// recalling from `memo` or computing and storing on `conn` in one read.
    pub(crate) fn tallies_on_conn(
        &self,
        conn: &Connection,
        memo: &CatalogMemo,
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
            let value = self.rows(conn, &text, &[], map)?;
            if let Some(k) = remembered {
                memo.keep_tallies(revision, k, value.clone());
            }
            Ok(value)
        };
        let (tally, less) = self.totals();
        let counted = recall_or(tally)?;
        if !less {
            return Ok(counted);
        }
        Ok(subtract_tallies(recall_or(ViewTally::Everything)?, counted))
    }

    /// The key a total over `rule`'s albums is remembered under, or none
    /// where it cannot be: what is in nobody's library moves with every
    /// account. Everyone's totals keep `key` as it is.
    fn remembered_as(&self, rule: ViewRule, key: &str) -> Option<String> {
        match rule {
            ViewRule::Everything => Some(key.to_owned()),
            ViewRule::Nobody => None,
            ViewRule::Mine | ViewRule::NotMine => {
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
    fn bind(&self, statement: &mut Statement<'_>, values: &[Value]) -> rusqlite::Result<()> {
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
    pub(crate) fn rows<T>(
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
    pub(crate) fn scalar<T: rusqlite::types::FromSql>(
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
fn read_size_on_conn(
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
    /// Whether `view` narrows what a list shows. A removal that lands after
    /// this read shows from the next request on, as one made after it.
    pub(crate) async fn view_scope(&self, view: &LibraryView) -> Result<ViewScope, StoreError> {
        if view.kind == LibraryViewKind::Server {
            return Ok(ViewScope::Everything(None));
        }
        let memo = self.catalog_memo();
        if !view.whole || view.kind != LibraryViewKind::Mine {
            return Ok(ViewScope::Narrowed(view.clone(), memo, None));
        }
        let view_owned = view.clone();
        let memo_read = memo.clone();
        let seen = self
            .read("library.view.head", move |conn| {
                Seen::read_in(conn, &view_owned, &memo_read)
            })
            .await?;
        if seen.is_everything() {
            Ok(ViewScope::Everything(seen.revision()))
        } else {
            Ok(ViewScope::Narrowed(view.clone(), memo, Some(seen)))
        }
    }

    /// `view` for reads that share no snapshot with its head: each applies
    /// the rule to the rows it meets.
    pub(crate) async fn seen(&self, view: &LibraryView) -> Result<Seen, StoreError> {
        if view.kind == LibraryViewKind::Server {
            return Ok(Seen::everything());
        }
        let view = view.clone();
        let memo = self.catalog_memo();
        self.read("library.view.head", move |conn| {
            Seen::read_in(conn, &view, &memo)
        })
        .await
    }

    /// `scope` in a read of its own, reusing the head already read when
    /// `scope` carries it, or none at all where nothing narrows.
    pub(crate) async fn seen_in(&self, scope: &ViewScope) -> Result<Seen, StoreError> {
        match scope {
            ViewScope::Everything(revision) => Ok(Seen::everything_at(*revision)),
            ViewScope::Narrowed(_, _, Some(seen)) => Ok(seen.clone()),
            ViewScope::Narrowed(view, memo, None) => {
                let view = view.clone();
                let memo = memo.clone();
                self.read("library.view.head", move |conn| {
                    Seen::read_in(conn, &view, &memo)
                })
                .await
            }
        }
    }

    /// Totals over the view, remembered under its key unless `personal`
    /// (hearts and ratings do not move the revision): `count` runs for the
    /// view's lead, and where the view leaves out the fewer albums its
    /// totals are everyone's, remembered for all, less theirs. The count
    /// may come from a later snapshot than its key; the write that made it
    /// later also moves the key, so nothing reads it for long.
    pub(crate) async fn seen_totals<F>(
        &self,
        seen: &Seen,
        key: &str,
        personal: bool,
        name: &'static str,
        count: F,
    ) -> Result<Vec<u64>, StoreError>
    where
        F: Fn(&Connection, &Seen, ViewLead) -> rusqlite::Result<Vec<u64>> + Clone + Send + 'static,
    {
        let (tally, less) = seen.totals();
        let counted = self
            .totals_of(seen, tally.lead(), key, personal, name, count.clone())
            .await?;
        if !less {
            return Ok(counted);
        }
        let all = self
            .totals_of(seen, ViewLead::Everything, key, personal, name, count)
            .await?;
        Ok(all
            .into_iter()
            .zip(counted)
            .map(|(all, left_out)| all.saturating_sub(left_out))
            .collect())
    }

    async fn totals_of<F>(
        &self,
        seen: &Seen,
        lead: ViewLead,
        key: &str,
        personal: bool,
        name: &'static str,
        count: F,
    ) -> Result<Vec<u64>, StoreError>
    where
        F: Fn(&Connection, &Seen, ViewLead) -> rusqlite::Result<Vec<u64>> + Send + 'static,
    {
        let key = seen.remembered_as(lead.rule(), key).filter(|_| !personal);
        let revision = seen.revision();
        let seen = seen.clone();
        let count = move |conn: &Connection| count(conn, &seen, lead);
        match key {
            Some(key) => self.totals_at(revision, key, name, count).await,
            None => self.read(name, count).await,
        }
    }

    /// Totals of the view's artists, remembered under its key unless
    /// `personal`. An artist can be on both sides of a view, so these never
    /// add up to everyone's: `count` reads the view's own
    /// [`Seen::artists`].
    pub(crate) async fn seen_artist_totals<F>(
        &self,
        seen: &Seen,
        key: &str,
        personal: bool,
        name: &'static str,
        count: F,
    ) -> Result<Vec<u64>, StoreError>
    where
        F: FnOnce(&Connection, &Seen) -> rusqlite::Result<Vec<u64>> + Send + 'static,
    {
        let key = seen.remembered_as(seen.rule, key).filter(|_| !personal);
        let revision = seen.revision();
        let seen = seen.clone();
        let count = move |conn: &Connection| count(conn, &seen);
        match key {
            Some(key) => self.totals_at(revision, key, name, count).await,
            None => self.read(name, count).await,
        }
    }

    /// Named tallies over the view, remembered and taken away as
    /// [`LocalCatalog::seen_totals`] does, in the order `rank` gives.
    pub(crate) async fn seen_tallies(
        &self,
        seen: &Seen,
        name: &'static str,
        statement: fn(ViewTally) -> String,
        map: fn(&Row<'_>) -> rusqlite::Result<Tally>,
    ) -> Result<Vec<Tally>, StoreError> {
        if seen.is_empty() {
            return Ok(Vec::new());
        }
        let memo = self.catalog_memo();
        let (tally, less) = seen.totals();
        if let Some(revision) = seen.revision() {
            let cached_counted = seen
                .remembered_as(tally.lead().rule(), name)
                .and_then(|key| memo.recall_tallies(revision, &key));
            if let Some(counted) = cached_counted {
                if !less {
                    return Ok(counted);
                }
                if let Some(all) = memo.recall_tallies(revision, name) {
                    return Ok(subtract_tallies(all, counted));
                }
            }
        }
        let held = seen.clone();
        self.read(name, move |conn| {
            held.tallies_on_conn(conn, &memo, name, statement, map)
        })
        .await
    }

    /// Where each of `albums`, all on the server, stands for the person.
    /// An album is left out only when its id is empty.
    pub(crate) async fn album_places(
        &self,
        view: &LibraryView,
        albums: impl IntoIterator<Item = &str>,
    ) -> Result<HashMap<String, LibraryPlace>, StoreError> {
        let mut ids: Vec<&str> = albums.into_iter().collect();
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
                .map(|id| (id.to_owned(), LibraryPlace::Yours))
                .collect());
        }
        let check_whole = view.whole;
        let owned_ids: Vec<String> = if check_whole {
            ids.iter().map(|id| (*id).to_owned()).collect()
        } else {
            Vec::new()
        };
        let list =
            serde_json::to_string(&ids).map_err(|error| StoreError::Internal(error.to_string()))?;
        let asked = Seen {
            view: view.clone(),
            ..Seen::everything()
        };
        self.read("library.view.places", move |conn| {
            if check_whole && asked.head(conn)?.removed == 0 {
                return Ok(owned_ids
                    .into_iter()
                    .map(|id| (id, LibraryPlace::Yours))
                    .collect());
            }
            asked.rows(
                conn,
                sql::ALBUM_PLACES.text(),
                &[Value::Text(list)],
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
        })
        .await
        .map(|places| places.into_iter().collect())
    }
}

/// Subtract `counted` (left-out tallies) from `all`, dropping empty buckets
/// and keeping descending-first, ascending-name order.
fn subtract_tallies(all: Vec<Tally>, counted: Vec<Tally>) -> Vec<Tally> {
    let mut left_out: HashMap<String, Tally> = counted
        .into_iter()
        .map(|tally| (tally.key.clone(), tally))
        .collect();
    let mut kept: Vec<Tally> = all
        .into_iter()
        .filter_map(|mut tally| {
            if let Some(out) = left_out.remove(&tally.key) {
                tally.first = tally.first.saturating_sub(out.first);
                tally.second = tally.second.saturating_sub(out.second);
            }
            (tally.first > 0).then_some(tally)
        })
        .collect();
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
