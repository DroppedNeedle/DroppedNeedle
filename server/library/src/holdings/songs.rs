//! Single songs of a person's library, and what happens to them when songs
//! move, are replaced or merge.
//!
//! An album a person has is whole, so songs that reach it later are theirs
//! too, or partial (`library_user_partial_albums`), so it holds only what
//! they chose. Either way the songs they do not see carry a mark, and a song
//! with no mark is theirs: a read tests one thing, and a mark stays with its
//! song wherever the song goes. The rules:
//!
//! 1. An album is whole only through an explicit ask or Add of the album.
//! 2. Taking a song out takes out that song: never the album, never a wait
//!    for anything else.
//! 3. Only taking the album out does that, and it beats every older ask.
//! 4. An album that lands is whole again, but for songs taken out since the
//!    person asked for it.
//! 5. Nobody else's act adds to a person's library or takes from it.
//! 6. A song they see stays theirs through an upgrade, a retag, a move, a
//!    merge and a split; one they took out stays out ([`follow_track`],
//!    [`carry_over`]).
//! 7. Two copies of a song are two songs: taking one out never hides the
//!    other.
//! 8. An ask becomes theirs by an approval, never by a move or a merge.

use std::collections::{BTreeMap, HashSet};

use droppedneedle_auth::{LibraryMode, Principal};
use rusqlite::{Connection, OptionalExtension, params};

use super::{HoldingState, account, json_ids, sql, state_for};

/// Why a person does not see a song of an album they have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkState {
    /// Their part of the album never held it.
    Absent,
    /// It waits for an admin.
    Asked,
    /// They took it out.
    Removed,
}

droppedneedle_kernel::spelled!(MarkState {
    Absent => "absent",
    Asked => "asked",
    Removed => "removed",
});

/// The files placed on one album: what a landing brings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub album: String,
    pub tracks: Vec<String>,
}

impl Placed {
    /// `(album, track)` pairs, grouped by album.
    pub fn group(pairs: impl IntoIterator<Item = (String, String)>) -> Vec<Self> {
        let mut albums: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (album, track) in pairs {
            albums.entry(album).or_default().push(track);
        }
        albums
            .into_iter()
            .map(|(album, tracks)| Self { album, tracks })
            .collect()
    }
}

fn album_row(
    conn: &Connection,
    user_id: &str,
    album: &str,
) -> rusqlite::Result<Option<sql::AlbumRow>> {
    conn.prepare_cached(sql::ALBUM_ROW.text())?
        .query_row(params![user_id, album], sql::AlbumRow::read)
        .optional()
}

fn partial_row(
    conn: &Connection,
    user_id: &str,
    album: &str,
) -> rusqlite::Result<Option<sql::PartialRow>> {
    conn.prepare_cached(sql::PARTIAL_ROW.text())?
        .query_row(params![user_id, album], sql::PartialRow::read)
        .optional()
}

pub(super) fn bump_revision(tx: &Connection, user_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::BUMP_REVISION.text())?
        .execute(params![user_id])?;
    Ok(())
}

fn set_partial(
    tx: &Connection,
    user_id: &str,
    album: &str,
    partial: &sql::PartialRow,
) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::SET_PARTIAL.text())?
        .execute(params![
            user_id,
            album,
            partial.removed_at,
            partial.moved_from,
            partial.whole_asked
        ])?;
    bump_revision(tx, user_id)
}

/// Every song of `album` but `but` that person `user_id` has no mark for
/// gets `state`.
fn mark_others(
    tx: &Connection,
    user_id: &str,
    album: &str,
    but: &[String],
    state: MarkState,
) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::MARK_OTHERS.text())?
        .execute(params![user_id, album, json_ids(but)?, state, 0])?;
    Ok(())
}

fn unmark_album(
    tx: &Connection,
    user_id: &str,
    album: &str,
    states: &[MarkState],
) -> rusqlite::Result<()> {
    let mut unmark = tx.prepare_cached(sql::UNMARK_ALBUM.text())?;
    for state in states {
        unmark.execute(params![user_id, album, state])?;
    }
    Ok(())
}

/// Person `user_id` has `album` whole from here on, keeping any explicit
/// single-song removals.
fn make_whole(tx: &Connection, user_id: &str, album: &str) -> rusqlite::Result<()> {
    let dropped = tx
        .prepare_cached(sql::DROP_PARTIALS.text())?
        .execute(params![user_id, json_ids(&[album])?])?;
    if dropped > 0 {
        bump_revision(tx, user_id)?;
    }
    unmark_album(tx, user_id, album, &[MarkState::Absent, MarkState::Asked])?;
    marks_stand_alone(tx, album, Some(user_id))
}

/// Person `user_id` has `album` whole afresh (whole-album approval or
/// resetting an emptied whole-asked partial): drops the partial row and clears
/// all track marks including `removed` so no 0-track ghost can remain.
fn make_whole_fresh(tx: &Connection, user_id: &str, album: &str) -> rusqlite::Result<()> {
    let dropped = tx
        .prepare_cached(sql::DROP_PARTIALS.text())?
        .execute(params![user_id, json_ids(&[album])?])?;
    if dropped > 0 {
        bump_revision(tx, user_id)?;
    }
    unmark_album(
        tx,
        user_id,
        album,
        &[MarkState::Absent, MarkState::Asked, MarkState::Removed],
    )?;
    marks_stand_alone(tx, album, Some(user_id))
}

fn marks_stand_alone(tx: &Connection, album: &str, user_id: Option<&str>) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::MARKS_STAND_ALONE.text())?
        .execute(params![album, user_id])?;
    Ok(())
}

/// The whole of `albums` landed for `holder`, or they added it: each album
/// that [`super::sql::LAND`] or [`super::sql::ADD`] left as theirs (or asked
/// for) is whole. Their marks go but for songs taken out since `pressed_at`
/// one by one, or since `asked_at` with the album. One they have in part
/// while this waits for an admin keeps that part and notes the ask; answers
/// how many of those did not wait before.
pub(super) fn settle_whole(
    tx: &Connection,
    user_id: &str,
    albums: &[String],
    state: HoldingState,
    pressed_at: i64,
    asked_at: i64,
) -> rusqlite::Result<usize> {
    let mut newly = 0;
    let mut whole: Vec<&String> = Vec::with_capacity(albums.len());
    for album in albums {
        let Some(row) = album_row(tx, user_id, album)? else {
            continue;
        };
        if row.state == HoldingState::Removed {
            continue;
        }
        if state == HoldingState::Asked
            && row.state == HoldingState::Added
            && let Some(mut partial) = partial_row(tx, user_id, album)?
        {
            if !partial.whole_asked {
                newly += 1;
            }
            partial.whole_asked = true;
            partial.moved_from = None;
            set_partial(tx, user_id, album, &partial)?;
            tx.prepare_cached(sql::REMARK_ALBUM.text())?
                .execute(params![user_id, album, MarkState::Absent, MarkState::Asked])?;
            continue;
        }
        whole.push(album);
    }
    if whole.is_empty() {
        return Ok(newly);
    }
    let list = json_ids(&whole)?;
    let dropped = tx
        .prepare_cached(sql::DROP_PARTIALS.text())?
        .execute(params![user_id, list])?;
    if dropped > 0 {
        bump_revision(tx, user_id)?;
    }
    tx.prepare_cached(sql::UNMARK_WHOLE.text())?
        .execute(params![user_id, list, pressed_at, asked_at])?;
    for album in whole {
        marks_stand_alone(tx, album, Some(user_id))?;
    }
    Ok(newly)
}

/// The albums among `placed` whose part person `user_id` got back only after
/// they took the album out later than `asked_at`: an album ask that old
/// brings nothing there.
pub(super) fn beaten_by_removal(
    conn: &Connection,
    user_id: &str,
    album: &str,
    asked_at: i64,
) -> rusqlite::Result<bool> {
    Ok(partial_row(conn, user_id, album)?.is_some_and(|partial| partial.removed_at > asked_at))
}

/// Songs `placed` land for `person` alone: the album becomes theirs in part
/// when they had none of it. A song or an album they took out after
/// `asked_at` stays out. Answers how many songs newly wait for an admin.
pub(super) fn land_songs(
    tx: &Connection,
    person: &Principal,
    placed: &Placed,
    approval: bool,
    asked_at: i64,
    at: i64,
) -> rusqlite::Result<usize> {
    if placed.tracks.is_empty() {
        return Ok(0);
    }
    let user_id = person.user_id();
    let album = placed.album.as_str();
    let state = state_for(person, approval);
    let row = album_row(tx, user_id, album)?;
    let partial = partial_row(tx, user_id, album)?;
    if partial
        .as_ref()
        .is_some_and(|partial| partial.removed_at > asked_at)
    {
        return Ok(0);
    }
    let songs = json_ids(&placed.tracks)?;
    let mut waits = false;
    let asks_more = state == HoldingState::Asked
        && row
            .as_ref()
            .is_some_and(|row| row.state == HoldingState::Asked);
    let mut newly = 0;
    match row {
        Some(row) if row.state == HoldingState::Removed && row.changed_at > asked_at => {
            return Ok(0);
        }
        Some(row) if row.state == HoldingState::Added => {
            waits = state == HoldingState::Asked;
        }
        Some(row) if row.state == HoldingState::Asked => {
            if state == HoldingState::Added {
                // What was asked for still waits; these songs do not.
                mark_others(tx, user_id, album, &placed.tracks, MarkState::Asked)?;
                set_partial(
                    tx,
                    user_id,
                    album,
                    &match partial {
                        Some(partial) => partial,
                        None => sql::PartialRow {
                            removed_at: 0,
                            moved_from: None,
                            whole_asked: true,
                        },
                    },
                )?;
                tx.prepare_cached(sql::SET_ALBUM_ROW.text())?
                    .execute(params![user_id, at, album, state])?;
            }
        }
        row => {
            mark_others(tx, user_id, album, &placed.tracks, MarkState::Absent)?;
            set_partial(
                tx,
                user_id,
                album,
                &sql::PartialRow {
                    removed_at: row.map_or(0, |row| row.changed_at),
                    moved_from: None,
                    whole_asked: false,
                },
            )?;
            tx.prepare_cached(sql::SET_ALBUM_ROW.text())?
                .execute(params![user_id, at, album, state])?;
            if state == HoldingState::Asked {
                newly = placed.tracks.len();
            }
        }
    }
    tx.prepare_cached(sql::SETTLE_PARTIAL.text())?
        .execute(params![user_id, album])?;
    if waits {
        newly = tx
            .prepare_cached(sql::ASK_SONGS.text())?
            .execute(params![user_id, songs, asked_at, at])?;
    } else {
        let shown = tx
            .prepare_cached(sql::UNMARK_SONGS.text())?
            .execute(params![user_id, songs, asked_at])?;
        if asks_more {
            newly = shown;
        }
    }
    Ok(newly)
}

/// The songs `track_ids` the server knows, by album.
pub fn placed_songs(conn: &Connection, track_ids: &[String]) -> rusqlite::Result<Vec<Placed>> {
    if track_ids.is_empty() {
        return Ok(Vec::new());
    }
    let pairs = conn
        .prepare_cached(sql::SONG_ALBUMS.text())?
        .query_map(params![json_ids(track_ids)?], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    Ok(Placed::group(pairs))
}

/// Every song of album `album`.
pub fn album_songs(conn: &Connection, album: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(sql::ALBUM_SONGS.text())?
        .query_map(params![album], |row| row.get(0))?
        .collect()
}

/// Whether someone but `user_id` added one of songs `track_ids` to their
/// library: removing its file would take it from them.
pub fn others_have(
    conn: &Connection,
    user_id: &str,
    track_ids: &[String],
) -> rusqlite::Result<bool> {
    conn.prepare_cached(sql::OTHERS_HAVE.text())?
        .query_row(params![user_id, json_ids(track_ids)?], |row| row.get(0))
}

/// What a person has of one album their library shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldPart {
    pub album: String,
    /// The whole album, else only a part.
    pub whole: bool,
    /// The songs they took out of a whole album, the songs they see of a
    /// part.
    pub songs: Vec<String>,
}

/// What `person` has of those of `albums` their library shows.
pub fn held_parts(
    conn: &Connection,
    person: &Principal,
    albums: &[String],
) -> rusqlite::Result<Vec<HeldPart>> {
    let user_id = person.user_id();
    let mut parts = Vec::with_capacity(albums.len());
    for album in albums {
        let shown = match album_row(conn, user_id, album)? {
            Some(row) => row.state != HoldingState::Removed,
            None => person.library_mode() == LibraryMode::Whole,
        };
        if !shown {
            continue;
        }
        let whole = person.library_mode() == LibraryMode::Whole
            || partial_row(conn, user_id, album)?.is_none();
        let songs = conn
            .prepare_cached(sql::SONGS_MARKED.text())?
            .query_map(params![user_id, album, whole], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        parts.push(HeldPart {
            album: album.clone(),
            whole,
            songs,
        });
    }
    Ok(parts)
}

/// `person` adds songs `track_ids` the server holds, over any removal.
/// Nothing downloads. An album they have none of becomes theirs in part.
pub fn add_songs(
    tx: &Connection,
    person: &Principal,
    track_ids: &[String],
    approval: bool,
    at: i64,
) -> rusqlite::Result<usize> {
    let mut newly = 0;
    for placed in placed_songs(tx, track_ids)? {
        newly += land_songs(tx, person, &placed, approval, i64::MAX, at)?;
    }
    Ok(newly)
}

/// Songs `track_ids` went into a playlist of `owner`'s own: they join the
/// owner's library where it has none of the album, or only a part without
/// them. Never over anything the owner took out.
pub(super) fn songs_from_playlist(
    tx: &Connection,
    owner: &Principal,
    track_ids: &[String],
    approval: bool,
    at: i64,
) -> rusqlite::Result<()> {
    if track_ids.is_empty() {
        return Ok(());
    }
    let removed: HashSet<String> = tx
        .prepare_cached(sql::REMOVED_SONGS_AMONG.text())?
        .query_map(params![owner.user_id(), json_ids(track_ids)?], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<_>>()?;
    for mut placed in placed_songs(tx, track_ids)? {
        let row = album_row(tx, owner.user_id(), &placed.album)?;
        if row.is_some_and(|row| row.state == HoldingState::Removed) {
            continue;
        }
        placed.tracks.retain(|track| !removed.contains(track));
        land_songs(tx, owner, &placed, approval, i64::MAX, at)?;
    }
    Ok(())
}

/// `person` takes songs `track_ids` out of their library. Files never move.
/// Removing the last remaining track of an album (partial or whole) also
/// removes the album so no empty "0 of N tracks" album stays behind; a
/// pending whole-album ask still waits.
pub fn remove_songs(
    tx: &Connection,
    person: &Principal,
    track_ids: &[String],
    at: i64,
) -> rusqlite::Result<()> {
    let user_id = person.user_id();
    let own = person.library_mode() == LibraryMode::Own;
    let restricted = !super::asks_open(person);
    let mut out: Vec<String> = Vec::new();
    let mut albums = Vec::new();
    for placed in placed_songs(tx, track_ids)? {
        let row = album_row(tx, user_id, &placed.album)?;
        let sees = match &row {
            Some(row) => row.state != HoldingState::Removed,
            None => !own,
        };
        if sees {
            out.extend(placed.tracks);
            albums.push(placed.album);
        }
    }
    if out.is_empty() {
        return Ok(());
    }
    tx.prepare_cached(sql::REMOVE_SONGS.text())?
        .execute(params![user_id, json_ids(&out)?, at, !own])?;
    for album in albums {
        tx.prepare_cached(sql::SETTLE_PARTIAL.text())?
            .execute(params![user_id, album])?;
        let left: bool = tx
            .prepare_cached(sql::ANY_SONG_LEFT.text())?
            .query_row(params![user_id, album, own, restricted], |row| row.get(0))?;
        if left {
            continue;
        }
        match partial_row(tx, user_id, &album)? {
            Some(partial) if own && partial.whole_asked => {
                // Nothing of it is theirs, and the whole still waits: clear
                // removed marks too so later whole-album approval leaves no
                // 0-track ghost.
                make_whole_fresh(tx, user_id, &album)?;
                tx.prepare_cached(sql::SET_ALBUM_ROW.text())?
                    .execute(params![user_id, at, album, HoldingState::Asked])?;
            }
            Some(_) if own => {
                drop_emptied(tx, &album)?;
            }
            _ => {
                // Removing the last visible track of a whole album removes the
                // album consistently with the Album page prompt.
                super::remove(tx, person, std::slice::from_ref(&album), at)?;
            }
        }
    }
    Ok(())
}

/// An admin decided account `user_id`'s asks on `albums`: those waiting
/// beside songs that are already theirs. Approved, the whole album (or the
/// songs asked for) is theirs; declined, only what they had stays (and any
/// album left with zero visible tracks is removed cleanly).
pub(super) fn decide_songs(
    tx: &Connection,
    user_id: &str,
    albums: &[String],
    approve: bool,
    at: i64,
) -> rusqlite::Result<Vec<String>> {
    let person = super::account(tx, user_id)?;
    let own = person
        .as_ref()
        .is_some_and(|p| p.library_mode() == LibraryMode::Own);
    let restricted = person.as_ref().is_some_and(|p| !super::asks_open(p));
    let mut decided = Vec::new();
    for album in albums {
        let Some(row) = album_row(tx, user_id, album)? else {
            continue;
        };
        if row.state != HoldingState::Added {
            continue;
        }
        let partial = partial_row(tx, user_id, album)?;
        let whole_asked = partial.as_ref().is_some_and(|partial| partial.whole_asked);
        let changed = if approve {
            let asked = tx
                .prepare_cached(sql::UNMARK_ALBUM.text())?
                .execute(params![user_id, album, MarkState::Asked])?;
            if whole_asked {
                make_whole_fresh(tx, user_id, album)?;
            }
            asked
        } else {
            let is_partial = partial.is_some();
            if let Some(mut partial) = partial.filter(|_| whole_asked) {
                partial.whole_asked = false;
                set_partial(tx, user_id, album, &partial)?;
            }
            let remarked = tx
                .prepare_cached(sql::REMARK_ALBUM.text())?
                .execute(params![
                    user_id,
                    album,
                    MarkState::Asked,
                    if is_partial {
                        MarkState::Absent
                    } else {
                        MarkState::Removed
                    }
                ])?;
            let left: bool = tx
                .prepare_cached(sql::ANY_SONG_LEFT.text())?
                .query_row(params![user_id, album, own, restricted], |row| row.get(0))?;
            if !left {
                if own && is_partial {
                    drop_emptied(tx, album)?;
                } else if let Some(person) = &person {
                    super::remove(tx, person, std::slice::from_ref(album), at)?;
                }
            }
            remarked
        };
        if changed > 0 || whole_asked {
            decided.push(album.clone());
        }
    }
    Ok(decided)
}

/// Carry every person's library over the songs that changed album since the
/// last call, from the album each left to the one it is on now.
pub(super) fn settle_moves(tx: &Connection) -> rusqlite::Result<()> {
    let moved = tx
        .prepare_cached(sql::MOVED_SONGS.text())?
        .query_map([], sql::MovedSong::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if moved.is_empty() {
        return Ok(());
    }
    tx.prepare_cached(sql::FORGET_MOVES.text())?.execute([])?;
    let mut pairs: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for song in moved {
        if song.from_album_id != song.to_album_id {
            pairs
                .entry((song.from_album_id, song.to_album_id))
                .or_default()
                .push(song.id);
        }
    }
    for ((from, to), songs) in &pairs {
        let emptied = !has_songs(tx, from)?;
        carry_over(tx, from, to, songs, false, emptied)?;
    }
    for (from, _) in pairs.keys() {
        drop_emptied(tx, from)?;
    }
    Ok(())
}

/// Clean up every account that now has zero visible indexed songs left on
/// `album`:
/// 1. Own-mode partial holders with `whole_asked = 1` convert cleanly to a
///    plain `asked` album row with no partial ghost.
/// 2. Own-mode partial holders with `whole_asked = 0` drop their album/partial
///    rows (keeping an earlier whole-album removal if `removed_at > 0`).
/// 3. Whole-mode users whose single-track `removed` marks now cover every
///    remaining indexed song on `album` have the album removed cleanly so no
///    empty `"0 of N"` album lingers.
pub fn drop_emptied(tx: &Connection, album: &str) -> rusqlite::Result<()> {
    let whole_asked_emptied: Vec<(String, i64)> = tx
        .prepare_cached(sql::EMPTIED_WHOLE_ASKED.text())?
        .query_map(params![album], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (user_id, changed_at) in whole_asked_emptied {
        make_whole_fresh(tx, &user_id, album)?;
        tx.prepare_cached(sql::SET_ALBUM_ROW.text())?
            .execute(params![user_id, changed_at, album, HoldingState::Asked])?;
    }
    for drop in [&sql::EMPTIED_TO_REMOVED, &sql::DROP_EMPTIED_ALBUMS] {
        tx.prepare_cached(drop.text())?.execute(params![album])?;
    }
    let dropped_users: Vec<String> = tx
        .prepare_cached(sql::DROP_EMPTIED_PARTS.text())?
        .query_map(params![album], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !dropped_users.is_empty() {
        let album_json = json_ids(&[album.to_owned()])?;
        for user_id in dropped_users {
            tx.prepare_cached(sql::DROP_SONG_ASKS.text())?
                .execute(params![user_id, &album_json])?;
        }
    }
    let whole_emptied: Vec<(String, i64)> = tx
        .prepare_cached(sql::EMPTIED_WHOLE_USERS.text())?
        .query_map(params![album], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (user_id, changed_at) in whole_emptied {
        if let Some(person) = super::account(tx, &user_id)? {
            super::remove(tx, &person, &[album.to_owned()], changed_at)?;
        }
    }
    Ok(())
}

/// Whether `person` sees one of `songs`, on an album their library shows.
fn any_seen(conn: &Connection, person: &Principal, songs: &[String]) -> rusqlite::Result<bool> {
    let whole = person.library_mode() == LibraryMode::Whole;
    conn.prepare_cached(sql::ANY_UNMARKED.text())?
        .query_row(params![person.user_id(), json_ids(songs)?, whole], |row| {
            row.get(0)
        })
}

fn has_songs(conn: &Connection, album: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(sql::HAS_SONGS.text())?
        .query_row(params![album], |row| row.get(0))
}

/// Album `retired` gave way to `survivor` and every song of it moved there.
pub(super) fn merge(tx: &Connection, retired: &str, survivor: &str) -> rusqlite::Result<()> {
    let moved = tx
        .prepare_cached(sql::MOVED_SONGS.text())?
        .query_map([], sql::MovedSong::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let songs: Vec<String> = moved
        .into_iter()
        .filter(|song| song.from_album_id == retired && song.to_album_id == survivor)
        .map(|song| song.id)
        .collect();
    carry_over(tx, retired, survivor, &songs, true, true)?;
    if !songs.is_empty() {
        let mut settled = tx.prepare_cached(sql::FORGET_MOVED_SONG.text())?;
        for song in &songs {
            settled.execute(params![song])?;
        }
    }
    Ok(())
}

/// Songs `moved` went from album `from` to `to` (they are on `to` now), or
/// were continued there; with `merge` all of `from` gave way to `to`, and
/// `emptied` says `from` has no streamable song left. For everyone with a
/// row on either: each song they saw they still see, each song they took out
/// stays out and each ask still waits, as the songs' own marks say. The
/// target is whole when theirs was, or when they had all of an album that
/// went there with everything; else they have the part they saw. An ask
/// never raises anything to theirs, and taking one album out never hides
/// another.
fn carry_over(
    tx: &Connection,
    from: &str,
    to: &str,
    moved: &[String],
    merge: bool,
    emptied: bool,
) -> rusqlite::Result<()> {
    let people = tx
        .prepare_cached(sql::PEOPLE_ON.text())?
        .query_map(params![from, to], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for user_id in people {
        let Some(person) = account(tx, &user_id)? else {
            continue;
        };
        carry_for(tx, &person, from, to, moved, merge, emptied)?;
    }
    marks_stand_alone(tx, to, None)
}

/// The songs among `placed` that are the same song as one person `user_id`
/// still has on album `from`: what a replacement of a part brings them.
pub fn same_songs(
    conn: &Connection,
    user_id: &str,
    from: &str,
    placed: &[Placed],
) -> rusqlite::Result<Vec<Placed>> {
    let mut found = Vec::new();
    for placed in placed {
        let tracks: Vec<String> = conn
            .prepare_cached(sql::SAME_SONGS.text())?
            .query_map(params![user_id, from, placed.album], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?
            .into_iter()
            .filter(|track| placed.tracks.contains(track))
            .collect();
        if !tracks.is_empty() {
            found.push(Placed {
                album: placed.album.clone(),
                tracks,
            });
        }
    }
    Ok(found)
}

fn carry_for(
    tx: &Connection,
    person: &Principal,
    from: &str,
    to: &str,
    moved: &[String],
    merge: bool,
    emptied: bool,
) -> rusqlite::Result<()> {
    use HoldingState::{Added, Asked, Removed};
    let user_id = person.user_id();
    let whole_library = person.library_mode() == LibraryMode::Whole;
    let source = album_row(tx, user_id, from)?;
    let target = album_row(tx, user_id, to)?;
    let target_state = target.as_ref().map(|row| row.state);
    let source_part = partial_row(tx, user_id, from)?;
    let target_part = partial_row(tx, user_id, to)?;
    // Songs of an album they had nothing of join one they have: theirs when
    // that is whole, as any song that reaches it.
    let never_had = || -> rusqlite::Result<()> {
        if target_part.is_some() {
            tx.prepare_cached(sql::MARK_SONGS.text())?.execute(params![
                user_id,
                json_ids(moved)?,
                MarkState::Absent,
                0
            ])?;
        } else {
            tx.prepare_cached(sql::UNMARK_ABSENT.text())?
                .execute(params![user_id, json_ids(moved)?])?;
        }
        Ok(())
    };
    let (had, had_at) = match &source {
        Some(row) if row.state != Removed => (row.state, row.changed_at),
        Some(row) => {
            // They took the source out: its songs say so themselves. Songs
            // it got since are ones they never had.
            match target_state {
                Some(Added | Asked) => {
                    never_had()?;
                    if let Some(mut part) =
                        target_part.filter(|part| merge && part.removed_at < row.changed_at)
                    {
                        part.removed_at = row.changed_at;
                        set_partial(tx, user_id, to, &part)?;
                    }
                }
                None if merge && !whole_library => {
                    tx.prepare_cached(sql::CARRY_ALBUM_ROW.text())?
                        .execute(params![user_id, row.changed_at, to, Removed])?;
                }
                Some(Removed) if merge => {
                    let at = target.as_ref().map_or(row.changed_at, |target| {
                        target.changed_at.max(row.changed_at)
                    });
                    tx.prepare_cached(sql::CARRY_ALBUM_ROW.text())?
                        .execute(params![user_id, at, to, Removed])?;
                }
                _ => {}
            }
            return Ok(());
        }
        None if whole_library => {
            if target_state == Some(Removed) && any_seen(tx, person, moved)? {
                // The songs they see bring the album back, without the ones
                // they took out with it.
                mark_others(tx, user_id, to, moved, MarkState::Removed)?;
                tx.prepare_cached(sql::DROP_ALBUM_ROW.text())?
                    .execute(params![user_id, to])?;
            }
            return Ok(());
        }
        None => {
            if matches!(target_state, Some(Added | Asked)) {
                never_had()?;
            }
            return Ok(());
        }
    };
    // Songs matched by what they are, where a merge moved no file.
    let same: Vec<String>;
    let moved: &[String] = if merge && moved.is_empty() && source_part.is_some() {
        same = tx
            .prepare_cached(sql::SAME_SONGS.text())?
            .query_map(params![user_id, from, to], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if same.is_empty() {
            return Ok(());
        }
        same.as_slice()
    } else {
        moved
    };
    let all_of_it = source_part.is_none() && (merge || emptied);
    let source_removed_at = source_part.as_ref().map_or(0, |part| part.removed_at);
    let source_wants_whole = source_part.as_ref().is_some_and(|part| part.whole_asked);
    match target_state {
        // Nothing they see went there: a removal, or having none of it, stands.
        None | Some(Removed) if !all_of_it && !any_seen(tx, person, moved)? => {}
        None | Some(Removed) => {
            tx.prepare_cached(sql::CARRY_ALBUM_ROW.text())?
                .execute(params![user_id, had_at, to, had])?;
            if all_of_it {
                make_whole(tx, user_id, to)?;
            } else {
                mark_others(tx, user_id, to, moved, MarkState::Absent)?;
                set_partial(
                    tx,
                    user_id,
                    to,
                    &sql::PartialRow {
                        removed_at: target
                            .filter(|row| row.state == Removed)
                            .map(|row| row.changed_at)
                            .into_iter()
                            .chain(merge.then_some(source_removed_at))
                            .max()
                            .unwrap_or(0),
                        moved_from: source_part.is_none().then(|| from.to_owned()),
                        whole_asked: source_wants_whole,
                    },
                )?;
            }
        }
        Some(Added) => match target_part {
            None => {
                let mut unmark = tx.prepare_cached(sql::UNMARK_ABSENT.text())?;
                unmark.execute(params![user_id, json_ids(moved)?])?;
                if had == Asked {
                    tx.prepare_cached(sql::MARK_SONGS.text())?.execute(params![
                        user_id,
                        json_ids(moved)?,
                        MarkState::Asked,
                        0
                    ])?;
                }
            }
            Some(mut part) => {
                let finishes = part.moved_from.as_deref() == Some(from);
                if had == Added && all_of_it && (merge || finishes) {
                    make_whole(tx, user_id, to)?;
                } else {
                    if had == Asked {
                        tx.prepare_cached(sql::MARK_SONGS.text())?.execute(params![
                            user_id,
                            json_ids(moved)?,
                            MarkState::Asked,
                            0
                        ])?;
                    }
                    if merge && source_removed_at > part.removed_at {
                        part.removed_at = source_removed_at;
                        set_partial(tx, user_id, to, &part)?;
                    }
                    if merge && (source_wants_whole || (had == Asked && all_of_it)) {
                        part.whole_asked = true;
                        set_partial(tx, user_id, to, &part)?;
                        tx.prepare_cached(sql::REMARK_ALBUM.text())?
                            .execute(params![user_id, to, MarkState::Absent, MarkState::Asked])?;
                    }
                }
            }
        },
        Some(Asked) if had == Added => {
            tx.prepare_cached(sql::CARRY_ALBUM_ROW.text())?
                .execute(params![user_id, had_at, to, Added])?;
            if all_of_it && merge {
                make_whole(tx, user_id, to)?;
            } else {
                mark_others(tx, user_id, to, moved, MarkState::Asked)?;
                let part = target_part.unwrap_or(sql::PartialRow {
                    removed_at: 0,
                    moved_from: None,
                    whole_asked: true,
                });
                set_partial(tx, user_id, to, &part)?;
            }
        }
        Some(Asked) => {
            if all_of_it && merge {
                make_whole(tx, user_id, to)?;
            } else if target_part.is_none() {
                tx.prepare_cached(sql::UNMARK_ABSENT.text())?
                    .execute(params![user_id, json_ids(moved)?])?;
            }
        }
    }
    Ok(())
}

/// Track `new` took the place of `old`: an upgrade, a retagged or moved file
/// that came back as a new row, or a copy that goes while another stays
/// (`side_by_side`: both were there). What each person had of `old` they have
/// of `new`; doing it twice changes nothing, and the other way round undoes
/// it.
pub fn follow_track(
    tx: &Connection,
    old: &str,
    new: &str,
    side_by_side: bool,
) -> rusqlite::Result<()> {
    if old == new {
        return Ok(());
    }
    let album_of = |track: &str| -> rusqlite::Result<Option<String>> {
        tx.prepare_cached(sql::ALBUM_OF_SONG.text())?
            .query_row(params![track], |row| row.get(0))
            .optional()
    };
    let (Some(old_album), Some(new_album)) = (album_of(old)?, album_of(new)?) else {
        return Ok(());
    };
    let mut marks: BTreeMap<String, (Option<sql::MarkRow>, Option<sql::MarkRow>)> = BTreeMap::new();
    for mark in tx
        .prepare_cached(sql::MARKS_ON.text())?
        .query_map(params![old, new], sql::MarkRow::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?
    {
        let both = marks.entry(mark.user_id.clone()).or_default();
        if mark.local_track_id == old {
            both.0 = Some(mark);
        } else {
            both.1 = Some(mark);
        }
    }
    let same_album = old_album == new_album;
    for (user_id, (on_old, on_new)) in marks {
        let saw_old = on_old.is_none()
            && match album_row(tx, &user_id, &old_album)? {
                Some(row) => row.state != HoldingState::Removed,
                None => account(tx, &user_id)?
                    .is_some_and(|person| person.library_mode() == LibraryMode::Whole),
            };
        follow_mark(
            tx,
            &user_id,
            old,
            new,
            on_old,
            on_new,
            side_by_side,
            saw_old,
        )?;
    }
    tx.prepare_cached(sql::KEPT_COPY_MOVED.text())?
        .execute(params![old, new])?;
    if !same_album {
        let emptied = !has_songs(tx, &old_album)?;
        carry_over(
            tx,
            &old_album,
            &new_album,
            &[new.to_owned()],
            false,
            emptied,
        )?;
    }
    tx.prepare_cached(sql::RETIRE_MARK.text())?
        .execute(params![old, new, old_album])?;
    if !same_album {
        drop_emptied(tx, &old_album)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn follow_mark(
    tx: &Connection,
    user_id: &str,
    old: &str,
    new: &str,
    on_old: Option<sql::MarkRow>,
    on_new: Option<sql::MarkRow>,
    side_by_side: bool,
    saw_old: bool,
) -> rusqlite::Result<()> {
    let set = |track: &str, mark: &sql::MarkRow| -> rusqlite::Result<()> {
        tx.prepare_cached(sql::SET_MARK.text())?.execute(params![
            user_id,
            track,
            mark.state,
            mark.changed_at,
            mark.by_album,
            mark.kept_copy,
            mark.moved_to
        ])?;
        Ok(())
    };
    let drop = |track: &str| -> rusqlite::Result<()> {
        tx.prepare_cached(sql::DROP_MARK.text())?
            .execute(params![user_id, track])?;
        Ok(())
    };
    let undoes = on_new
        .as_ref()
        .is_some_and(|mark| mark.moved_to.as_deref() == Some(old));
    match (on_old, on_new) {
        // Followed before: what stands on the row that has it now is what
        // they did since.
        (Some(mark), _) if mark.moved_to.is_some() => Ok(()),
        // `new` handed its mark to `old`, and gets it back.
        (Some(mut mark), Some(_)) if undoes => {
            mark.moved_to = None;
            set(new, &mark)?;
            mark.moved_to = Some(new.to_owned());
            set(old, &mark)
        }
        (None, Some(_)) if undoes => drop(new),
        (Some(mut mark), on_new) => {
            if let Some(kept) = &mark.kept_copy {
                let stays: bool = kept != new
                    && tx
                        .prepare_cached(sql::STILL_SEEN.text())?
                        .query_row(params![user_id, kept], |row| row.get(0))?;
                if !stays {
                    // The other copy they kept is this one, or carries on in it.
                    return Ok(());
                }
            }
            let stands = match &on_new {
                Some(newer) => {
                    newer.state != MarkState::Absent && newer.changed_at >= mark.changed_at
                }
                None => side_by_side,
            };
            if !stands {
                set(new, &mark)?;
            }
            mark.moved_to = Some(new.to_owned());
            set(old, &mark)
        }
        (None, Some(mark)) => {
            // They saw `old`. `new` arrived on a part of the album without
            // it, or is the copy they had taken out while they kept `old`.
            if mark.kept_copy.as_deref() == Some(old)
                || (mark.state == MarkState::Absent && saw_old)
            {
                drop(new)
            } else {
                Ok(())
            }
        }
        (None, None) => Ok(()),
    }
}

/// Track `track` is new on its album and its MusicBrainz identity is known:
/// it takes the place of rows of the same song that are gone, so whoever took
/// the song out does not get it back.
pub fn arrived(tx: &Connection, track: &str) -> rusqlite::Result<()> {
    let gone = tx
        .prepare_cached(sql::GONE_SAME_SONGS.text())?
        .query_map(params![track], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for old in gone {
        follow_track(tx, &old, track, false)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "songs_tests.rs"]
mod tests;
