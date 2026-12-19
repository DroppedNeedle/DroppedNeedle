//! The playback rule on writes. A person whose library is restricted (an
//! own library whose adds wait) may add to a Jam, or to a playlist someone
//! else owns, only songs they may play
//! ([`droppedneedle_media::stream::local_files::may_play_on`]), so their
//! own choices never widen what they, or anyone reading those lists, can
//! play. Their own playlists keep any song: its album waits for approval.

use crate::collections::store::playlists::NewEntry;
use droppedneedle_library::holdings;
use droppedneedle_media::stream::local_files::may_play_on;
use rusqlite::Connection;

/// Whether `ids` hold a track account `user_id` may not play at `now`, read
/// in `conn`'s snapshot (a write's own transaction): false for anyone whose
/// library is not restricted, at the cost of one key read and no heap work.
pub(crate) fn refuses_tracks<'a>(
    conn: &Connection,
    user_id: &str,
    ids: impl IntoIterator<Item = &'a str>,
    now: i64,
) -> rusqlite::Result<bool> {
    let mut ids = ids.into_iter().peekable();
    if ids.peek().is_none() || !restricted(conn, user_id)? {
        return Ok(false);
    }
    let songs: Vec<String> = ids.map(str::to_owned).collect();
    unplayable(conn, user_id, &songs, now)
}

/// Whether `entries` hold a song account `user_id` may not play at `now`;
/// the caller adds them to someone else's playlist. A restricted person
/// adds only library songs: an entry with no library file is refused too.
pub(crate) fn refuses_entries(
    conn: &Connection,
    user_id: &str,
    entries: &[NewEntry],
    now: i64,
) -> rusqlite::Result<bool> {
    if entries.is_empty() || !restricted(conn, user_id)? {
        return Ok(false);
    }
    let Some(songs) = entries
        .iter()
        .map(|entry| entry.library_file_id.clone())
        .collect::<Option<Vec<String>>>()
    else {
        return Ok(true);
    };
    unplayable(conn, user_id, &songs, now)
}

fn restricted(conn: &Connection, user_id: &str) -> rusqlite::Result<bool> {
    Ok(holdings::account(conn, user_id)?.is_some_and(|person| person.restricted()))
}

fn unplayable(
    conn: &Connection,
    user_id: &str,
    songs: &[String],
    now: i64,
) -> rusqlite::Result<bool> {
    let allowed = may_play_on(conn, user_id, songs, now)?;
    Ok(songs.iter().any(|id| !allowed.contains(id)))
}
