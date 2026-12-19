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

/// The tracks among `ids` account `user_id` may not play at `now`, read in
/// `conn`'s snapshot (a write's own transaction): none for anyone whose
/// library is not restricted, at the cost of one key read.
pub(crate) fn unplayable(
    conn: &Connection,
    user_id: &str,
    ids: &[String],
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    if ids.is_empty()
        || !holdings::account(conn, user_id)?.is_some_and(|person| person.restricted())
    {
        return Ok(Vec::new());
    }
    let allowed = may_play_on(conn, user_id, ids, now)?;
    Ok(ids
        .iter()
        .filter(|id| !allowed.contains(*id))
        .cloned()
        .collect())
}

/// Whether `entries` hold a library song account `user_id` may not play at
/// `now`; the caller adds them to a playlist, and refuses them when it is
/// someone else's.
pub(crate) fn refuses_entries(
    conn: &Connection,
    user_id: &str,
    entries: &[NewEntry],
    now: i64,
) -> rusqlite::Result<bool> {
    let songs: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.library_file_id.clone())
        .collect();
    Ok(!unplayable(conn, user_id, &songs, now)?.is_empty())
}
