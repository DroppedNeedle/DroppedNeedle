//! Songs put in a person's own playlist put their albums in that
//! person's library (`droppedneedle_library::holdings::from_playlist`). A
//! list the app made (a Weekly Mix, a list on rotation, a Discover list)
//! adds nothing, and a song leaving a list later takes nothing out.

use droppedneedle_library::holdings::{self, HoldingState};
use rusqlite::{OptionalExtension, Transaction, params};

use super::super::sql;

/// Entries `entry_ids` of playlist `playlist_id` were added or gained a
/// library file at `now` (ms): when it is a person's own list, the albums
/// of their files join the owner's library, a collaborator's adds included.
///
/// Approval belongs to the song, not the playlist: only a song an approved
/// Spotify sync took from Spotify is approved, and every other song in the
/// same list follows the owner's own rule. So a caller that writes source
/// songs calls this after them. An album reached both ways is approved.
pub(super) fn hold_listed_albums(
    tx: &Transaction,
    playlist_id: &str,
    entry_ids: &[String],
    now: i64,
) -> rusqlite::Result<()> {
    if entry_ids.is_empty() {
        return Ok(());
    }
    let Some(owner) = tx
        .prepare_cached(sql::OWN_LIST_OWNER.text())?
        .query_row(params![playlist_id], |row| row.get::<_, String>(0))
        .optional()?
    else {
        return Ok(());
    };
    let Some(person) = holdings::account(tx, &owner)? else {
        return Ok(());
    };
    let ids = serde_json::to_string(entry_ids)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    // When the owner's adds do not wait, every song lands as `added` regardless
    // of any sync grant, so skip the per-entry grant checks.
    if holdings::state_for(&person, false) == HoldingState::Added {
        let tracks: Vec<String> = tx
            .prepare_cached(sql::LIST_ENTRY_FILES.text())?
            .query_map(params![playlist_id, ids], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        return holdings::from_playlist(tx, &person, &tracks, false, now);
    }
    let files = tx
        .prepare_cached(sql::OWN_LIST_FILES.text())?
        .query_map(params![playlist_id, ids], sql::OwnListFile::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if files.is_empty() {
        return Ok(());
    }
    let (approved, rest): (Vec<_>, Vec<_>) = files.into_iter().partition(|file| file.approved);
    // Approved first: a later write leaves the row it finds.
    for (files, approval) in [(approved, true), (rest, false)] {
        let tracks: Vec<String> = files.into_iter().map(|file| file.track_id).collect();
        holdings::from_playlist(tx, &person, &tracks, approval, now)?;
    }
    Ok(())
}
