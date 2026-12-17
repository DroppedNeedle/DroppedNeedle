//! Each person's library: the albums they added, asked for or removed,
//! out of the one set of albums the server holds.
//!
//! A person sees the whole library (every album except those they
//! removed) or only their own (the albums they added). Their rows live in
//! `library_user_albums`, keyed by album row, so re-identifying, changing
//! edition, detaching, an admin's removal and Put back need no work here.
//!
//! Every write goes through this module, on the writer lane, inside the
//! caller's transaction; `source_gates.rs` lists the files allowed to call
//! it. One rule, [`state_for`], decides whether an album lands as theirs
//! or waits for an admin. Explicit writes ([`land`]) write over an ask,
//! and over a removal older than the ask that brought the album. Automatic
//! ones ([`from_playlist`], [`follow_continuation`], and the migration's
//! trigger when songs move to another album row) only fill a person's
//! missing rows, so they never bring back a removal. [`follow_album`] is
//! the one exception: a retired album's row wins over the survivor's
//! older removal, and its `added` over the survivor's `asked`, as the
//! newer and the more explicit row. A removal never spreads: removing one
//! album never hides another.
//!
//! The read rule every library list applies lives beside the statements
//! ([`crate::visible_album!`], [`crate::view_sees_track!`],
//! [`crate::member_rows!`], [`crate::in_nobodys_library!`] and
//! [`sql::HEAD`]).

pub mod sql;

use std::collections::HashMap;

use droppedneedle_auth::{LibraryMode, LibrarySetting, Principal, Role};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Where an album stands in one person's library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldingState {
    /// Theirs.
    Added,
    /// Waiting for an admin before it is theirs.
    Asked,
    /// Taken out of a whole library.
    Removed,
}

droppedneedle_kernel::spelled!(HoldingState {
    Added => "added",
    Asked => "asked",
    Removed => "removed",
});

/// A person whose library an album lands in, with whether the write
/// carries an admin's approval and when they asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub user_id: String,
    /// Their ask needs no admin: their role or a grant covered it, or an
    /// admin approved it or picked for them.
    pub approval: bool,
    /// When they asked (ms): a removal made after it stands.
    pub asked_at: i64,
}

/// The one approval rule: an album lands as the person's own when they see
/// the whole library, when their adds do not wait, or when the write
/// carries an admin's approval; otherwise it waits as an ask.
pub fn state_for(person: &Principal, approval: bool) -> HoldingState {
    if person.library_mode() == LibraryMode::Whole || !person.adds_wait() || approval {
        HoldingState::Added
    } else {
        HoldingState::Asked
    }
}

/// The principal work done for an account acts as, from its row.
fn acting(row: sql::Account) -> Principal {
    Principal::acting_for(
        row.id,
        Role::from_stored(&row.role),
        LibrarySetting::from_stored(row.library_mode, row.adds_need_approval),
        row.name,
    )
}

/// Account `user_id` as its row has it now, as the principal work done for
/// it acts as: role, library setting and the name its requests show.
/// `None` when the account is gone. Every reader that acts for a stored
/// account goes through here.
pub fn account(conn: &Connection, user_id: &str) -> rusqlite::Result<Option<Principal>> {
    conn.prepare_cached(sql::ACCOUNT.text())?
        .query_row(params![user_id], sql::Account::read)
        .optional()
        .map(|found| found.map(acting))
}

/// JSON text of `ids`, for a statement reading them with `json_each`.
fn json_ids(ids: &[String]) -> rusqlite::Result<String> {
    serde_json::to_string(ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// Music was placed on `albums`: each holder gains them under
/// [`state_for`]. Keyed on where the files went, so a partial landing, a
/// late identification and a replayed commit land the same albums.
pub fn land(
    tx: &Connection,
    albums: &[String],
    holders: &[Holder],
    at: i64,
) -> rusqlite::Result<()> {
    if albums.is_empty() || holders.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = holders
        .iter()
        .map(|holder| holder.user_id.clone())
        .collect();
    let accounts: HashMap<String, Principal> = tx
        .prepare_cached(sql::ACCOUNTS.text())?
        .query_map(params![json_ids(&ids)?], sql::Account::read)?
        .map(|row| row.map(|row| (row.id.clone(), acting(row))))
        .collect::<rusqlite::Result<_>>()?;
    let mut write = tx.prepare_cached(sql::LAND.text())?;
    for holder in holders {
        let Some(person) = accounts.get(&holder.user_id) else {
            continue;
        };
        let state = state_for(person, holder.approval);
        for album in albums {
            write.execute(params![holder.user_id, at, album, state, holder.asked_at])?;
        }
    }
    Ok(())
}

/// Files `track_ids` were placed: the albums they went to land for
/// `holders`, as [`land`] does, in one read.
pub fn land_tracks(
    tx: &Connection,
    track_ids: &[String],
    holders: &[Holder],
    at: i64,
) -> rusqlite::Result<()> {
    let albums: Vec<String> = tx
        .prepare_cached(sql::ALBUMS_OF_TRACKS.text())?
        .query_map(params![json_ids(track_ids)?], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    land(tx, &albums, holders, at)
}

/// Songs `track_ids` went into a playlist of `owner`'s own: their albums
/// join the owner's library under [`state_for`], where the owner has no
/// row. Sticky: a song leaving the playlist later takes nothing out.
pub fn from_playlist(
    tx: &Connection,
    owner: &str,
    track_ids: &[String],
    approval: bool,
    at: i64,
) -> rusqlite::Result<()> {
    if track_ids.is_empty() {
        return Ok(());
    }
    let Some(person) = account(tx, owner)? else {
        return Ok(());
    };
    tx.prepare_cached(sql::ADD_TRACK_ALBUMS.text())?
        .execute(params![
            owner,
            at,
            json_ids(track_ids)?,
            state_for(&person, approval)
        ])?;
    Ok(())
}

/// Album `retired` gave way to `survivor`: everyone who added it gains the
/// survivor, keeping the retired row for an Undo, and its asks move. Each
/// lands where the person has no row on the survivor, only a removal
/// older than theirs, or, for an `added`, only an ask. Removals stay
/// behind.
pub fn follow_album(tx: &Connection, retired: &str, survivor: &str) -> rusqlite::Result<()> {
    let mut follow = tx.prepare_cached(sql::FOLLOW_ALBUM.text())?;
    for state in [HoldingState::Added, HoldingState::Asked] {
        follow.execute(params![retired, survivor, state])?;
    }
    tx.prepare_cached(sql::DROP_ALBUM_ASKS.text())?
        .execute(params![retired])?;
    Ok(())
}

/// Missing track `old` continued into track `new`: everyone who added the
/// old track's album gains the new track's album.
pub fn follow_continuation(tx: &Connection, old: &str, new: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::FOLLOW_CONTINUATION.text())?
        .execute(params![old, new])?;
    Ok(())
}
