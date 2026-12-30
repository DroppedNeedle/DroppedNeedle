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
//! it. Which songs of an album a person has is [`songs`]; the album rows
//! here say whether their library shows the album at all. One rule, [`state_for`], decides whether an album lands as theirs
//! or waits for an admin. Explicit writes ([`land`]) write over an ask,
//! and over a removal older than the ask that brought the album. Automatic
//! ones ([`from_playlist`]) only fill what a person lacks, so they never
//! bring back a removal. Songs that change album take each person's
//! library along ([`follow_moved_albums`], [`follow_album`]): who saw a
//! song still does. A removal never spreads: removing one album never hides
//! another.
//!
//! The read rule every library list applies lives beside the statements
//! ([`crate::visible_album!`], [`crate::view_sees_track!`],
//! [`crate::member_rows!`], [`crate::in_nobodys_library!`] and
//! [`sql::HEAD`]). Per-person holding counts and monotonic change
//! revisions are kept in `library_user_stats` by three triggers on
//! `library_user_albums` so [`sql::HEAD`] reads one primary-key row;
//! rebuilding `library_user_albums` must recreate those triggers and
//! re-backfill `library_user_stats`.

pub mod songs;

pub use songs::{
    HeldPart, Placed, add_songs, album_songs, drop_emptied, held_parts, others_have, placed_songs,
    remove_songs, same_songs,
};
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
    /// What they asked for. A holder stored before asks said so gets the
    /// songs that were placed.
    #[serde(default)]
    pub wants: Wants,
    /// Their last Request or Add (ms), when a Retry moved [`Self::asked_at`]
    /// since: a song taken out after it stays out of the album.
    #[serde(default)]
    pub pressed_at: Option<i64>,
}

/// What an ask brings into the asker's library when it lands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wants {
    /// The songs placed for it.
    #[default]
    Songs,
    /// The whole album they are on, with every song that reaches it later.
    Album,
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

/// What a read for `person` keeps: their library where it leaves anything
/// out (an own library always does, a whole one once it removed an album or
/// a song), else every album, as everyone's read. One primary-key seek on
/// the head.
pub fn keep(conn: &Connection, person: &Principal) -> rusqlite::Result<sql::Keep> {
    let mut head = conn.prepare_cached(sql::HEAD.text())?;
    bind_view(&mut head, person)?;
    let mut rows = head.raw_query();
    let (removed, marks) = match rows.next()? {
        Some(row) => {
            let head = sql::Head::read(row)?;
            (head.removed, head.marks)
        }
        None => (0, false),
    };
    Ok(if marks {
        sql::Keep::MineSongs
    } else if removed > 0 || person.library_mode() == LibraryMode::Own {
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

/// A restricted user for whom a [`land`] left albums or songs waiting that did
/// not wait before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskedLanded {
    pub user_id: String,
    pub requester_name: Option<String>,
    pub count: usize,
    /// Whether `count` is of songs, not albums.
    pub songs: bool,
}

/// Whether `user_id`'s library shows what `placed` brought: at least one of its
/// songs, and none of them waits for an admin. With nothing placed, whether
/// nothing of theirs waits.
pub fn user_sees_landed(
    conn: &Connection,
    user_id: &str,
    placed: &[Placed],
) -> rusqlite::Result<bool> {
    let Some(person) = account(conn, user_id)? else {
        return Ok(false);
    };
    let tracks: Vec<&String> = placed.iter().flat_map(|placed| &placed.tracks).collect();
    if tracks.is_empty() {
        return Ok(asks_open(&person));
    }
    let mut sees = conn.prepare_cached(sql::SEES_LANDED.text())?;
    bind_view(&mut sees, &person)?;
    if let Some(index) = sees.parameter_index(":tracks")? {
        sees.raw_bind_parameter(index, json_ids(&tracks)?)?;
    }
    let mut rows = sees.raw_query();
    rows.next()?.map_or(Ok(false), |row| row.get(0))
}

/// Music was placed: each holder gains the albums or songs they asked for
/// under [`state_for`]. Keyed on where the files went, so a partial landing,
/// a late identification and a replayed commit land the same. Reads each
/// holder's account by primary key inside the write loop (one PK seek per
/// holder, measured faster than passing a JSON id list or scanning
/// `auth_users`). Answers the holders for whom something newly waits for an
/// admin.
pub fn land(
    tx: &Connection,
    placed: &[Placed],
    holders: &[Holder],
    at: i64,
) -> rusqlite::Result<Vec<AskedLanded>> {
    if placed.is_empty() || holders.is_empty() {
        return Ok(Vec::new());
    }
    let mut asked = Vec::new();
    for holder in holders {
        let Some(person) = account(tx, &holder.user_id)? else {
            continue;
        };
        if holder.wants == Wants::Songs {
            let mut count = 0;
            for placed in placed {
                count +=
                    songs::land_songs(tx, &person, placed, holder.approval, holder.asked_at, at)?;
            }
            if count > 0 {
                asked.push(AskedLanded {
                    user_id: holder.user_id.clone(),
                    requester_name: Some(person.username_display().to_owned()),
                    count,
                    songs: true,
                });
            }
            continue;
        }
        let mut albums = Vec::with_capacity(placed.len());
        for placed in placed {
            if !songs::beaten_by_removal(tx, &holder.user_id, &placed.album, holder.asked_at)? {
                albums.push(placed.album.clone());
            }
        }
        let state = state_for(&person, holder.approval);
        let waits = if let [album] = albums.as_slice() {
            tx.prepare_cached(sql::LAND.text())?.execute(params![
                holder.user_id,
                at,
                album,
                state,
                holder.asked_at
            ])?
        } else {
            tx.prepare_cached(sql::LAND_MANY.text())?.execute(params![
                holder.user_id,
                at,
                json_ids(&albums)?,
                state,
                holder.asked_at
            ])?
        };
        let parts = songs::settle_whole(
            tx,
            &holder.user_id,
            &albums,
            state,
            holder.pressed_at.unwrap_or(holder.asked_at),
            holder.asked_at,
        )?;
        if state == HoldingState::Asked && waits + parts > 0 {
            asked.push(AskedLanded {
                user_id: holder.user_id.clone(),
                requester_name: Some(person.username_display().to_owned()),
                count: waits + parts,
                songs: false,
            });
        }
    }
    Ok(asked)
}

/// Songs `track_ids` went into a playlist of `owner`'s own: they join the
/// owner's library under [`state_for`], never over a song or an album the
/// owner took out. Sticky: a song leaving the playlist later takes nothing
/// out.
pub fn from_playlist(
    tx: &Connection,
    owner: &Principal,
    track_ids: &[String],
    approval: bool,
    at: i64,
) -> rusqlite::Result<()> {
    songs::songs_from_playlist(tx, owner, track_ids, approval, at)
}

/// Album `retired` gave way to `survivor`, where its songs are now: everyone
/// keeps what they saw of either ([`songs`]). The retired row stays for an
/// Undo, and its asks move.
pub fn follow_album(tx: &Connection, retired: &str, survivor: &str) -> rusqlite::Result<()> {
    songs::merge(tx, retired, survivor)?;
    tx.prepare_cached(sql::DROP_ALBUM_ASKS.text())?
        .execute(params![retired])?;
    Ok(())
}

/// Songs moved from one album onto another in this transaction: everyone
/// who saw them still does. The songs are the ones `library_track_moves`
/// noted, so one call after any number of moves carries them all.
pub fn follow_moved_albums(tx: &Connection) -> rusqlite::Result<()> {
    songs::settle_moves(tx)
}

/// `person` adds the whole of `album_ids` (live albums the server holds; others are
/// skipped) from the server, under [`state_for`]: an album with no row
/// joins, one they removed comes back, and one already theirs or asked for
/// stays as it is. So a removal followed by an Add asks again while their
/// adds wait. Answers how many albums changed: while adds wait, those that
/// newly do.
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
    let list = json_ids(album_ids)?;
    let state = state_for(person, approval);
    let partly: i64 = tx
        .prepare_cached(sql::COUNT_PARTIALS.text())?
        .query_row(params![person.user_id(), list], |row| row.get(0))?;
    let added =
        tx.prepare_cached(sql::ADD.text())?
            .execute(params![person.user_id(), at, list, state])?;
    let parts = songs::settle_whole(tx, person.user_id(), album_ids, state, i64::MAX, i64::MAX)?;
    Ok(added
        + match state {
            HoldingState::Asked => parts,
            _ => usize::try_from(partly).unwrap_or(0),
        })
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
    let whole = person.library_mode() == LibraryMode::Whole;
    // Only what their library shows: songs that reached an album since they
    // took it out are not theirs to take out again.
    let shown = tx
        .prepare_cached(sql::SHOWN.text())?
        .query_map(
            params![person.user_id(), json_ids(album_ids)?, whole],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let ids = json_ids(&shown)?;
    if !asks_open(person) {
        tx.prepare_cached(sql::CANCEL_ASKS.text())?
            .execute(params![person.user_id(), ids])?;
    }
    tx.prepare_cached(sql::REMOVE_HELD.text())?
        .execute(params![person.user_id(), at, ids])?;
    if whole {
        tx.prepare_cached(sql::REMOVE_UNHELD.text())?
            .execute(params![person.user_id(), at, ids])?;
    }
    tx.prepare_cached(sql::REMOVE_WITH_ALBUM.text())?
        .execute(params![person.user_id(), ids, whole])?;
    let dropped = tx
        .prepare_cached(sql::DROP_PARTIALS.text())?
        .execute(params![person.user_id(), ids])?;
    if dropped > 0 {
        songs::bump_revision(tx, person.user_id())?;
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
    // Asks beside songs already theirs first: approving an album's own ask
    // makes it theirs as asked, whole or in part.
    let approved = if approve.is_empty() {
        0
    } else {
        songs::decide_songs(tx, user_id, approve, true, at)?.len()
            + tx.prepare_cached(sql::APPROVE_ASKS.text())?
                .execute(params![user_id, at, json_ids(approve)?])?
    };
    let mut declined = songs::decide_songs(tx, user_id, reject, false, at)?;
    let dropped: Vec<String> = if reject.is_empty() {
        Vec::new()
    } else {
        tx.prepare_cached(sql::DECLINE_ASKS.text())?
            .query_map(params![user_id, json_ids(reject)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    if !dropped.is_empty() {
        let ids = json_ids(&dropped)?;
        for statement in [sql::DROP_SONG_ASKS, sql::DROP_PARTIALS] {
            tx.prepare_cached(statement.text())?
                .execute(params![user_id, ids])?;
        }
        declined.extend(dropped);
    }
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
    // An add is of the whole album: what they had of it in part counts too.
    let (users, albums) = (json_ids(user_ids)?, json_ids(album_ids)?);
    let mut bumped: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut partly = tx.prepare_cached(sql::DROP_PARTIALS_OF.text())?;
    let mut rows = partly.query(params![users, albums])?;
    while let Some(row) = rows.next()? {
        let user: String = row.get(0)?;
        *changed.entry(user.clone()).or_insert(0) += 1;
        bumped.insert(user);
    }
    drop(rows);
    drop(partly);
    for user in bumped {
        songs::bump_revision(tx, &user)?;
    }
    tx.prepare_cached(sql::UNMARK_WHOLE_FOR.text())?
        .execute(params![users, albums])?;
    Ok(changed)
}

/// `person` moved from the whole library to an own one: `albums` (those
/// their album requests brought) start it whole and `songs` (those their
/// song requests brought and those in their own playlists) in part, all
/// listed before the write, each with whether an approval covers it, under
/// [`state_for`], where they have no row. A removal stays.
pub fn seed_on_switch(
    tx: &Connection,
    person: &Principal,
    albums: &[(String, bool)],
    songs: &[(String, bool)],
    at: i64,
) -> rusqlite::Result<()> {
    let of = |all: &[(String, bool)], approval: bool| -> Vec<String> {
        all.iter()
            .filter(|(_, approved)| *approved == approval)
            .map(|(id, _)| id.clone())
            .collect()
    };
    let mut seed = tx.prepare_cached(sql::SEED.text())?;
    for approval in [true, false] {
        let ids = of(albums, approval);
        if !ids.is_empty() {
            seed.execute(params![
                person.user_id(),
                at,
                json_ids(&ids)?,
                state_for(person, approval)
            ])?;
        }
    }
    for approval in [true, false] {
        from_playlist(tx, person, &of(songs, approval), approval, at)?;
    }
    Ok(())
}

/// Every indexed track explicitly removed by at least one person that nobody
/// currently holds or asks for, with its newest removal timestamp (unix ms).
/// Call on `read_long`.
pub fn taken_out_by_all(conn: &Connection) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut statement = conn.prepare_cached(sql::TAKEN_OUT_BY_ALL.text())?;
    let rows = statement.query_map([], |row| {
        let parsed = sql::UnheldTrack::read(row)?;
        Ok((parsed.local_track_id, parsed.removed_at))
    })?;
    rows.collect()
}

/// The subset of `track_ids` that are still indexed, explicitly removed by at
/// least one person, and held or asked for by nobody, with each track's newest
/// removal timestamp (unix ms).
pub fn unheld_among(
    conn: &Connection,
    track_ids: &[String],
) -> rusqlite::Result<Vec<(String, i64)>> {
    if track_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare_cached(sql::UNHELD_AMONG.text())?;
    let rows = statement.query_map(params![json_ids(track_ids)?], |row| {
        let parsed = sql::UnheldTrack::read(row)?;
        Ok((parsed.local_track_id, parsed.removed_at))
    })?;
    rows.collect()
}

/// Whether any account (including untouched `whole`-mode accounts) currently
/// holds or asks for any track in `track_ids`.
pub fn anyone_holds_tracks(conn: &Connection, track_ids: &[String]) -> rusqlite::Result<bool> {
    if track_ids.is_empty() {
        return Ok(false);
    }
    conn.prepare_cached(sql::ANYONE_HOLDS_AMONG.text())?
        .query_row(params![json_ids(track_ids)?], |row| row.get(0))
}
