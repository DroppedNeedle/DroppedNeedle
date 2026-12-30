//! Reads outside the library lists that keep only what one person's
//! library shows: Home and Discover shelves, the candidate pool, radio,
//! Daily Mixes, app-made and smart lists, the Later pile and concerts.
//!
//! Each such statement is a family over [`MineRule`]. With no view its
//! `Everything` text is the statement as it reads for everyone, so a
//! person who sees the whole library and removed nothing pays one head
//! seek and nothing else.

use std::collections::HashSet;

use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_library::holdings;
use droppedneedle_library::holdings::sql::Keep;
use rusqlite::types::{ToSqlOutput, Value, ValueRef};
use rusqlite::{Connection, Row, ToSql};

use super::sql::{MineRule, bind_order};
use super::{LibraryView, Seen, ViewRule};

impl LibraryView {
    /// The library of account `user_id` as its row has it now, for work done
    /// for it with no request; `None` when the account is gone.
    pub(crate) fn of_account(conn: &Connection, user_id: &str) -> rusqlite::Result<Option<Self>> {
        Ok(holdings::account(conn, user_id)?.map(|person| Self::mine(&person)))
    }
}

impl Seen {
    /// What a choice remembered for this view is keyed by: nothing where it
    /// narrows nothing, so everyone shares one, else the person's library
    /// at its latest change.
    pub(crate) fn memo_key(&self) -> String {
        if self.is_everything() {
            String::new()
        } else {
            self.generation(self.stamp)
        }
    }

    /// What a player app's read keeps for this view: everything where it
    /// narrows nothing, else the person's own library by the read rule.
    pub(crate) fn keep(&self) -> Keep {
        match self.mine_rule() {
            MineRule::Everything => Keep::Everything,
            MineRule::WalkWhole | MineRule::WalkOwn => Keep::Mine,
            MineRule::WalkWholeSongs | MineRule::WalkOwnSongs => Keep::MineSongs,
        }
    }

    /// The rule a read outside the library lists applies for this view.
    /// Those reads keep the person's own library or everything; a view of
    /// another part has no rule here and reads everything.
    pub(crate) fn mine_rule(&self) -> MineRule {
        match self.rule {
            ViewRule::Everything => MineRule::Everything,
            ViewRule::Mine => match (self.view.whole, self.by_song()) {
                (true, false) => MineRule::WalkWhole,
                (false, false) => MineRule::WalkOwn,
                (true, true) => MineRule::WalkWholeSongs,
                (false, true) => MineRule::WalkOwnSongs,
            },
            ViewRule::NotMine | ViewRule::Nobody | ViewRule::MineSongs | ViewRule::NotMineSongs => {
                debug_assert!(
                    false,
                    "reads outside the lists keep only a person's own library"
                );
                MineRule::Everything
            }
        }
    }

    /// What of a server-wide album list this view shows, read from the
    /// person's rows in `conn`'s snapshot.
    pub(crate) fn mine_album_filter(&self, conn: &Connection) -> rusqlite::Result<MineAlbumFilter> {
        match self.mine_rule() {
            MineRule::Everything => Ok(MineAlbumFilter::Everything),
            MineRule::WalkOwn | MineRule::WalkOwnSongs if self.is_empty() => {
                Ok(MineAlbumFilter::Empty)
            }
            MineRule::WalkWhole | MineRule::WalkWholeSongs => Ok(MineAlbumFilter::Hidden(
                self.rows(conn, super::sql::VIEW_HIDDEN_ALBUM_IDS.text(), &[], |row| {
                    row.get::<_, String>(0)
                })?
                .into_iter()
                .collect(),
            )),
            MineRule::WalkOwn | MineRule::WalkOwnSongs => Ok(MineAlbumFilter::Members(
                self.rows(conn, super::sql::VIEW_MEMBER_ALBUM_IDS.text(), &[], |row| {
                    row.get::<_, String>(0)
                })?
                .into_iter()
                .collect(),
            )),
        }
    }
}

/// What of a server-wide album list one view keeps: every album, none, all
/// but the albums a whole library hides, or the albums an own library holds.
pub(crate) enum MineAlbumFilter {
    Everything,
    Empty,
    Hidden(HashSet<String>),
    Members(HashSet<String>),
}

impl MineAlbumFilter {
    /// Whether the album `album_id` is in what the view shows.
    pub(crate) fn keeps(&self, album_id: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Empty => false,
            Self::Hidden(hidden) => !hidden.contains(album_id),
            Self::Members(members) => members.contains(album_id),
        }
    }
}

/// The rows `statement` reads for `view` in `conn`'s snapshot over
/// `values`, given as its `Everything` text numbers them.
pub(crate) fn mine_rows<T>(
    conn: &Connection,
    view: &LibraryView,
    statement: impl Fn(MineRule) -> String,
    values: &[Value],
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    kept_rows(conn, &Seen::rule_in(conn, view)?, statement, values, map)
}

/// [`mine_rows`] for a view already read in `conn`'s snapshot.
pub(crate) fn kept_rows<T>(
    conn: &Connection,
    seen: &Seen,
    statement: impl Fn(MineRule) -> String,
    values: &[Value],
    mut map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut found = Vec::new();
    seen.walk(conn, statement, values, |row| {
        found.push(map(row)?);
        Ok(true)
    })?;
    Ok(found)
}

impl Seen {
    /// Step through the rows `statement` reads for this view over `values`
    /// (numbered as its `Everything` text binds them) while `each` answers
    /// `true`.
    pub(crate) fn walk(
        &self,
        conn: &Connection,
        statement: impl Fn(MineRule) -> String,
        values: &[Value],
        mut each: impl FnMut(&Row<'_>) -> rusqlite::Result<bool>,
    ) -> rusqlite::Result<()> {
        let rule = self.mine_rule();
        let ordered = if rule == MineRule::Everything {
            values.to_vec()
        } else {
            ordered(&statement(MineRule::Everything), values)?
        };
        let mut prepared = conn.prepare_cached(&statement(rule))?;
        self.bind(&mut prepared, &ordered)?;
        let mut rows = prepared.raw_query();
        while let Some(row) = rows.next()? {
            if !each(row)? {
                break;
            }
        }
        Ok(())
    }
}

/// `values`, numbered as `everything` binds them, in the order a narrowed
/// text with plain binds reads them.
fn ordered(everything: &str, values: &[Value]) -> rusqlite::Result<Vec<Value>> {
    bind_order(everything)
        .into_iter()
        .map(|number| {
            values
                .get(number.wrapping_sub(1))
                .cloned()
                .ok_or(rusqlite::Error::InvalidParameterCount(number, values.len()))
        })
        .collect()
}

/// [`mine_rows`] in a read of its own.
pub(crate) async fn read_mine<T, F>(
    db: &Db,
    name: &'static str,
    view: &LibraryView,
    statement: impl Fn(MineRule) -> String + Send + 'static,
    values: Vec<Value>,
    map: F,
) -> Result<Vec<T>, DbError>
where
    T: Send + 'static,
    F: FnMut(&Row<'_>) -> rusqlite::Result<T> + Send + 'static,
{
    let view = view.clone();
    db.read(name, move |conn| {
        Ok(mine_rows(conn, &view, statement, &values, map)?)
    })
    .await
}

/// [`LibraryView::of_account`] in a read of its own, for background work
/// that acts for a stored account.
pub(crate) async fn account_view(db: &Db, user_id: &str) -> Result<Option<LibraryView>, DbError> {
    let user_id = user_id.to_owned();
    db.read("library.view.account", move |conn| {
        Ok(LibraryView::of_account(conn, &user_id)?)
    })
    .await
}

/// [`mine_rows`] for work done for account `user_id` with no request: its
/// view is read from its row in the same snapshot. Nothing when the account
/// is gone.
pub(crate) fn account_rows<T>(
    conn: &Connection,
    user_id: &str,
    statement: impl Fn(MineRule) -> String,
    values: &[Value],
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    match LibraryView::of_account(conn, user_id)? {
        Some(view) => mine_rows(conn, &view, statement, values, map),
        None => Ok(Vec::new()),
    }
}

/// [`account_rows`] in a read of its own.
pub(crate) async fn read_account<T, F>(
    db: &Db,
    name: &'static str,
    user_id: &str,
    statement: impl Fn(MineRule) -> String + Send + 'static,
    values: Vec<Value>,
    map: F,
) -> Result<Vec<T>, DbError>
where
    T: Send + 'static,
    F: FnMut(&Row<'_>) -> rusqlite::Result<T> + Send + 'static,
{
    let user_id = user_id.to_owned();
    db.read(name, move |conn| {
        Ok(account_rows(conn, &user_id, statement, &values, map)?)
    })
    .await
}

/// [`account_rows`] on the long read pool, for background reads that may scan
/// catalog-scale tables without occupying the short request pool.
pub(crate) async fn read_account_long<T, F>(
    db: &Db,
    name: &'static str,
    user_id: &str,
    statement: impl Fn(MineRule) -> String + Send + 'static,
    values: Vec<Value>,
    map: F,
) -> Result<Vec<T>, DbError>
where
    T: Send + 'static,
    F: FnMut(&Row<'_>) -> rusqlite::Result<T> + Send + 'static,
{
    let user_id = user_id.to_owned();
    db.read_long_async(name, move |conn| {
        Ok(account_rows(conn, &user_id, statement, &values, map)?)
    })
    .await
}

/// `params` as owned values, for a read that binds them by [`bind_order`].
pub(crate) fn values(params: &[&dyn ToSql]) -> rusqlite::Result<Vec<Value>> {
    params
        .iter()
        .map(|param| {
            Ok(match param.to_sql()? {
                ToSqlOutput::Owned(value) => value,
                ToSqlOutput::Borrowed(value) => match value {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(value) => Value::Integer(value),
                    ValueRef::Real(value) => Value::Real(value),
                    ValueRef::Text(value) => {
                        Value::Text(String::from_utf8_lossy(value).into_owned())
                    }
                    ValueRef::Blob(value) => Value::Blob(value.to_vec()),
                },
                _ => return Err(rusqlite::Error::InvalidQuery),
            })
        })
        .collect()
}

/// Run `statement` for `view` in `conn`'s snapshot over `values`, given as
/// its `Everything` text numbers them: a write that keeps what the person's
/// library shows.
pub(crate) fn mine_execute(
    conn: &Connection,
    view: &LibraryView,
    statement: impl Fn(MineRule) -> String,
    values: &[Value],
) -> rusqlite::Result<usize> {
    let seen = Seen::rule_in(conn, view)?;
    let rule = seen.mine_rule();
    let ordered = if rule == MineRule::Everything {
        values.to_vec()
    } else {
        ordered(&statement(MineRule::Everything), values)?
    };
    let mut prepared = conn.prepare_cached(&statement(rule))?;
    seen.bind(&mut prepared, &ordered)?;
    prepared.raw_execute()
}
