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
//! ones ([`from_playlist`] and [`follow_moved_albums`]) only fill a
//! person's missing rows, so they never bring back a removal. [`follow_album`]
//! is the one exception: a retired album's row wins over the survivor's
//! older removal, and its `added` over the survivor's `asked`, as the
//! newer and the more explicit row. A removal never spreads: removing one
//! album never hides another.
//!
//! The read rule every library list applies lives beside the statements
//! ([`crate::visible_album!`], [`crate::view_sees_track!`],
//! [`crate::member_rows!`], [`crate::in_nobodys_library!`] and
//! [`sql::HEAD`]). Per-person holding counts and monotonic change
//! revisions are kept in `library_user_stats` by three triggers on
//! `library_user_albums` so [`sql::HEAD`] reads one primary-key row;
//! rebuilding `library_user_albums` must recreate those triggers and
//! re-backfill `library_user_stats`.

pub mod sql;

use std::collections::HashMap;

use droppedneedle_auth::{LibraryMode, LibrarySetting, Principal, Role};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Where an album stands in the caller's library, best first.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LibraryPlace {
    /// In their library.
    Yours,
    /// Asked for, waiting for an administrator.
    Waiting,
    /// On the server, not in their library.
    OnServer,
    /// Not on the server.
    #[default]
    NotHeld,
}

droppedneedle_kernel::spelled!(LibraryPlace {
    Yours => "yours",
    Waiting => "waiting",
    OnServer => "on_server",
    NotHeld => "not_held",
});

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

/// What a read for `person` keeps: their library where it leaves any album
/// out (an own library always does, a whole one once it removed one), else
/// every album, as everyone's read. One primary-key seek on the head.
pub fn keep(conn: &Connection, person: &Principal) -> rusqlite::Result<sql::Keep> {
    if person.library_mode() == LibraryMode::Own {
        return Ok(sql::Keep::Mine);
    }
    let mut head = conn.prepare_cached(sql::HEAD.text())?;
    bind_view(&mut head, person)?;
    let mut rows = head.raw_query();
    let removed = match rows.next()? {
        Some(row) => sql::Head::read(row)?.removed,
        None => 0,
    };
    Ok(if removed > 0 {
        sql::Keep::Mine
    } else {
        sql::Keep::Everything
    })
}

/// Whether `person`'s asks read as theirs: always in a whole library, and
/// in an own one when their adds need no approval.
pub fn asks_open(person: &Principal) -> bool {
    person.library().asks_open(person.role())
}

/// Bind the read rule's named values (`:view_user`, `:view_whole`,
/// `:view_open`) for `person` wherever `statement` names them.
pub fn bind_view(
    statement: &mut rusqlite::Statement<'_>,
    person: &Principal,
) -> rusqlite::Result<()> {
    let whole = person.library_mode() == LibraryMode::Whole;
    let values: [(&str, rusqlite::types::Value); 3] = [
        (":view_user", person.user_id().to_owned().into()),
        (":view_whole", i64::from(whole).into()),
        (":view_open", i64::from(asks_open(person)).into()),
    ];
    for (name, value) in values {
        if let Some(at) = statement.parameter_index(name)? {
            statement.raw_bind_parameter(at, value)?;
        }
    }
    Ok(())
}

/// JSON text of `ids`, for a statement reading them with `json_each`.
pub fn json_ids<S: Serialize>(ids: &[S]) -> rusqlite::Result<String> {
    serde_json::to_string(ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// A restricted user whose library received newly `asked` holding rows during
/// [`land`]. Only actual row writes (`changed > 0`) are reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskedLanded {
    pub user_id: String,
    pub requester_name: Option<String>,
    pub count: usize,
}

/// Whether `user_id` currently sees at least one of `album_ids` in their
/// library, matching [`view_sees_album!`] semantics (whole library unless
/// removed; own library when `added`, or `asked` while asks are open).
/// When `album_ids` is empty, returns whether the user is unrestricted
/// (`whole` or `!adds_wait`).
pub fn user_sees_any_album(
    conn: &Connection,
    user_id: &str,
    album_ids: &[String],
) -> rusqlite::Result<bool> {
    let Some(person) = account(conn, user_id)? else {
        return Ok(false);
    };
    let whole = person.library_mode() == LibraryMode::Whole;
    let open = asks_open(&person);
    if album_ids.is_empty() {
        return Ok(whole || open);
    }
    let mut stmt = conn.prepare_cached(sql::USER_ALBUM_STATE.text())?;
    for album_id in album_ids {
        let state: Option<HoldingState> = stmt
            .query_row(params![user_id, album_id], |row| row.get(0))
            .optional()?;
        let visible = match state {
            Some(HoldingState::Added) => true,
            Some(HoldingState::Asked) => open,
            Some(HoldingState::Removed) => false,
            None => whole,
        };
        if visible {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Music was placed on `albums`: each holder gains them under
/// [`state_for`]. Keyed on where the files went, so a partial landing, a
/// late identification and a replayed commit land the same albums. Reads
/// each holder's account by primary key inside the write loop (one PK seek
/// per holder, measured faster than passing a JSON id list or scanning
/// `auth_users`). Returns restricted holders for whom at least one `asked`
/// row was newly written (`changed > 0`).
pub fn land(
    tx: &Connection,
    albums: &[String],
    holders: &[Holder],
    at: i64,
) -> rusqlite::Result<Vec<AskedLanded>> {
    if albums.is_empty() || holders.is_empty() {
        return Ok(Vec::new());
    }
    let mut asked = Vec::new();
    if albums.len() == 1 {
        let album = &albums[0];
        let mut write = tx.prepare_cached(sql::LAND.text())?;
        for holder in holders {
            let Some(person) = account(tx, &holder.user_id)? else {
                continue;
            };
            let state = state_for(&person, holder.approval);
            let changed =
                write.execute(params![holder.user_id, at, album, state, holder.asked_at])?;
            if state == HoldingState::Asked && changed > 0 {
                asked.push(AskedLanded {
                    user_id: holder.user_id.clone(),
                    requester_name: Some(person.username_display().to_owned()),
                    count: changed,
                });
            }
        }
        return Ok(asked);
    }
    let album_list = json_ids(albums)?;
    let mut write = tx.prepare_cached(sql::LAND_MANY.text())?;
    for holder in holders {
        let Some(person) = account(tx, &holder.user_id)? else {
            continue;
        };
        let state = state_for(&person, holder.approval);
        let changed = write.execute(params![
            holder.user_id,
            at,
            album_list,
            state,
            holder.asked_at
        ])?;
        if state == HoldingState::Asked && changed > 0 {
            asked.push(AskedLanded {
                user_id: holder.user_id.clone(),
                requester_name: Some(person.username_display().to_owned()),
                count: changed,
            });
        }
    }
    Ok(asked)
}

/// Songs `track_ids` went into a playlist of `owner`'s own: their albums
/// join the owner's library under [`state_for`], where the owner has no
/// row. Sticky: a song leaving the playlist later takes nothing out.
pub fn from_playlist(
    tx: &Connection,
    owner: &Principal,
    track_ids: &[String],
    approval: bool,
    at: i64,
) -> rusqlite::Result<()> {
    if track_ids.is_empty() {
        return Ok(());
    }
    tx.prepare_cached(sql::ADD_TRACK_ALBUMS.text())?
        .execute(params![
            owner.user_id(),
            at,
            json_ids(track_ids)?,
            state_for(owner, approval)
        ])?;
    Ok(())
}

/// Album `retired` gave way to `survivor`: everyone who added it gains the
/// survivor, keeping the retired row for an Undo, and its asks move. Each
/// lands where the person has no row on the survivor, only a removal
/// older than theirs, or, for an `added`, only an ask. Removals stay
/// behind.
pub fn follow_album(tx: &Connection, retired: &str, survivor: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::FOLLOW_ALBUM.text())?
        .execute(params![retired, survivor])?;
    tx.prepare_cached(sql::DROP_ALBUM_ASKS.text())?
        .execute(params![retired])?;
    Ok(())
}

/// Songs moved or continued from one album onto another: for each distinct
/// `(old_album, new_album)` pair, everyone who added `old_album` gains
/// `new_album` where they have no row there. Only `added` travels.
pub fn follow_moved_albums<S, T>(
    tx: &Connection,
    pairs: impl IntoIterator<Item = (S, T)>,
) -> rusqlite::Result<()>
where
    S: AsRef<str>,
    T: AsRef<str>,
{
    let mut iter = pairs.into_iter().peekable();
    if iter.peek().is_none() {
        return Ok(());
    }
    let mut follow = tx.prepare_cached(sql::FOLLOW_MOVED_ALBUM.text())?;
    for (old, new) in iter {
        let (old, new) = (old.as_ref(), new.as_ref());
        if old != new {
            follow.execute(params![old, new])?;
        }
    }
    Ok(())
}

/// `person` adds `album_ids` (live albums the server holds; others are
/// skipped) from the server, under [`state_for`]: an album with no row
/// joins, one they removed comes back, and one already theirs or asked for
/// stays as it is. So a removal followed by an Add asks again while their
/// adds wait. Answers how many rows were inserted or updated.
pub fn add(
    tx: &Connection,
    person: &Principal,
    album_ids: &[String],
    approval: bool,
    at: i64,
) -> rusqlite::Result<usize> {
    if album_ids.is_empty() {
        return Ok(0);
    }
    tx.prepare_cached(sql::ADD.text())?.execute(params![
        person.user_id(),
        at,
        json_ids(album_ids)?,
        state_for(person, approval)
    ])
}

/// `person` takes `album_ids` out of their library. Files never move. An
/// ask they wait on is cancelled (the row goes, so the album can be asked
/// for again); an album theirs, or an ask that reads as theirs, becomes
/// removed; a whole library also hides albums it has no row for. An own
/// library has nothing to hide of an album it never had.
pub fn remove(
    tx: &Connection,
    person: &Principal,
    album_ids: &[String],
    at: i64,
) -> rusqlite::Result<()> {
    if album_ids.is_empty() {
        return Ok(());
    }
    let ids = json_ids(album_ids)?;
    if !asks_open(person) {
        tx.prepare_cached(sql::CANCEL_ASKS.text())?
            .execute(params![person.user_id(), ids])?;
    }
    tx.prepare_cached(sql::REMOVE_HELD.text())?
        .execute(params![person.user_id(), at, ids])?;
    if person.library_mode() == LibraryMode::Whole {
        tx.prepare_cached(sql::REMOVE_UNHELD.text())?
            .execute(params![person.user_id(), at, ids])?;
    }
    Ok(())
}

/// An admin decides account `user_id`'s asks: `approve` become theirs,
/// `reject` are dropped (back on the server to ask for again). Albums not
/// asked for, and asks not named, stay as they are. Answers how many were
/// approved, and the albums whose ask was declined.
pub fn decide(
    tx: &Connection,
    user_id: &str,
    approve: &[String],
    reject: &[String],
    at: i64,
) -> rusqlite::Result<(usize, Vec<String>)> {
    let approved = if approve.is_empty() {
        0
    } else {
        tx.prepare_cached(sql::APPROVE_ASKS.text())?
            .execute(params![user_id, at, json_ids(approve)?])?
    };
    let declined = if reject.is_empty() {
        Vec::new()
    } else {
        tx.prepare_cached(sql::DECLINE_ASKS.text())?
            .query_map(params![user_id, json_ids(reject)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    Ok((approved, declined))
}

/// An admin adds `album_ids` (live albums the server holds) to the
/// libraries of `user_ids`, over any state and never waiting: an explicit,
/// visible act each person can undo with Remove. A whole library with no
/// row gains one too, kept for a later switch to an own library. Neither
/// list may repeat an id. Answers how many albums changed for each account.
pub fn admin_add(
    tx: &Connection,
    user_ids: &[String],
    album_ids: &[String],
    at: i64,
) -> rusqlite::Result<HashMap<String, u32>> {
    let mut changed = HashMap::new();
    if user_ids.is_empty() || album_ids.is_empty() {
        return Ok(changed);
    }
    let mut write = tx.prepare_cached(sql::ADMIN_ADD.text())?;
    let mut rows = write.query(params![at, json_ids(user_ids)?, json_ids(album_ids)?])?;
    while let Some(row) = rows.next()? {
        *changed.entry(row.get::<_, String>(0)?).or_insert(0) += 1;
    }
    Ok(changed)
}

/// `person` moved from the whole library to an own one: `albums` (the
/// albums their requests brought and those of songs in their own playlists,
/// listed before the write, each with whether an approval covers it) start
/// it, under [`state_for`], where they have no row. A removal stays.
pub fn seed_on_switch(
    tx: &Connection,
    person: &Principal,
    albums: &[(String, bool)],
    at: i64,
) -> rusqlite::Result<()> {
    let mut seed = tx.prepare_cached(sql::SEED.text())?;
    for approval in [true, false] {
        let ids: Vec<&str> = albums
            .iter()
            .filter(|(_, approved)| *approved == approval)
            .map(|(album, _)| album.as_str())
            .collect();
        if !ids.is_empty() {
            seed.execute(params![
                person.user_id(),
                at,
                json_ids(&ids)?,
                state_for(person, approval)
            ])?;
        }
    }
    Ok(())
}
