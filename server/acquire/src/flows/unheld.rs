//! Songs people took out of their libraries until nobody had them go to the
//! recycle bin, once they have stayed so for the days the settings name.
//!
//! Only a song someone took out counts ([`taken_out_by_all`]), so files an
//! admin or a scan put on the server for nobody stay, and switching an
//! account to its own library sends nothing to the bin. A person's
//! playlist, a running share and an ask keep a song too.

use std::collections::HashSet;

use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_library::holdings::taken_out_by_all;
use droppedneedle_library::removal::{LIBRARY_OFF, MutationError, RECYCLE_BIN_UNKNOWN};
use rusqlite::{Connection, params};

use super::loops::PruneDeps;
use super::sql;
use crate::requests::error::RequestsError;

/// One pass stops opening albums after this many songs. The next prune goes
/// on with the rest.
const SONGS_A_PASS: usize = 200;
const DAY: i64 = 86_400;
/// Who the removal's record names.
const ACTOR: &str = "system";

fn json(ids: &[String]) -> String {
    serde_json::Value::from(ids).to_string()
}

/// The songs nobody has and nothing keeps at `now` (unix seconds).
fn unheld(conn: &Connection, now: i64) -> rusqlite::Result<Vec<String>> {
    let mut songs = taken_out_by_all(conn)?;
    if songs.is_empty() {
        return Ok(songs);
    }
    let kept: HashSet<String> = conn
        .prepare_cached(sql::KEPT_SONGS.text())?
        .query_map(params![json(&songs), now], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    songs.retain(|song| !kept.contains(song));
    Ok(songs)
}

/// Bring the list of unheld songs up to date at `now`, then answer those on
/// it for `days`, by album, longest first. Without `days` the list empties,
/// so turning the clean-up on starts every song afresh.
fn note(
    tx: &Connection,
    days: Option<u64>,
    now: i64,
) -> rusqlite::Result<Vec<(String, Vec<String>)>> {
    let songs = match days {
        Some(_) => unheld(tx, now)?,
        None => Vec::new(),
    };
    let songs = json(&songs);
    tx.prepare_cached(sql::FORGET_UNHELD.text())?
        .execute([&songs])?;
    let Some(days) = days else {
        return Ok(Vec::new());
    };
    tx.prepare_cached(sql::NOTE_UNHELD.text())?
        .execute(params![songs, now])?;
    let days = i64::try_from(days).unwrap_or(i64::MAX);
    let since = now.saturating_sub(days.saturating_mul(DAY));
    let mut albums: Vec<(String, Vec<String>)> = Vec::new();
    let mut due = tx.prepare_cached(sql::UNHELD_SINCE.text())?;
    let mut rows = due.query([since])?;
    while let Some(row) = rows.next()? {
        let (album, song): (String, String) = (row.get(0)?, row.get(1)?);
        match albums.last_mut() {
            Some((last, songs)) if *last == album => songs.push(song),
            _ => albums.push((album, vec![song])),
        }
    }
    Ok(albums)
}

/// Move the songs nobody has had for `days` to the recycle bin, and answer
/// how many went. Each album is looked at again right before it goes, so a
/// song someone added meanwhile stays.
pub(super) async fn recycle_unheld(
    deps: &PruneDeps,
    days: Option<u64>,
    now: i64,
) -> Result<u64, RequestsError> {
    let store = |error: DbError| RequestsError::internal(&error.to_string());
    let db = deps.db.db();
    let due = db
        .write(Lane::Background, "acquire.unheld.note", move |tx| {
            Ok::<_, DbError>(note(tx, days, now)?)
        })
        .await
        .map_err(store)?;
    let mut gone = 0;
    for (album, songs) in due {
        if gone >= SONGS_A_PASS {
            break;
        }
        let still = db
            .read("acquire.unheld.look_again", move |conn| {
                let unheld: HashSet<String> = unheld(conn, now)?.into_iter().collect();
                let mut songs = songs;
                songs.retain(|song| unheld.contains(song));
                Ok::<_, DbError>(songs)
            })
            .await
            .map_err(store)?;
        if still.is_empty() {
            continue;
        }
        let library = deps.albums.clone();
        let of = album.clone();
        let removed =
            tokio::task::spawn_blocking(move || library.recycle_songs(&of, &still, ACTOR))
                .await
                .map_err(|error| RequestsError::internal(&format_args!("clean-up: {error}")))?;
        match removed {
            Ok(songs) => {
                tracing::info!(%album, songs, "songs nobody has any more went to the recycle bin");
                gone += songs;
            }
            Err(MutationError::Conflict(reason))
                if reason == LIBRARY_OFF || reason.code == RECYCLE_BIN_UNKNOWN =>
            {
                tracing::info!("the clean-up of songs nobody has waits: {}", reason.message);
                break;
            }
            Err(error) => {
                tracing::warn!(%album, ?error, "songs nobody has could not be recycled");
            }
        }
    }
    Ok(gone as u64)
}

#[cfg(test)]
#[path = "unheld_tests.rs"]
mod tests;
